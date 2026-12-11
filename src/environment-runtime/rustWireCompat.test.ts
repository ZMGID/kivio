import { describe, expect, it, vi } from 'vitest'
import {
  normalizeDesktopPreviewTunnelInfo,
  normalizeKivioLinkHostSnapshot,
} from '../api/environmentContracts'
import { normalizePeerRelaySnapshot } from '../api/peerHandoffContracts'
import { createMemoryCredentialVault, EnvironmentAuthorizationService } from './authorization'
import type { ConnectionDriver, ConnectionDriverProgress, EnvironmentConnectionLease } from './driver'
import type { ConnectionCatalogEntry, PreparedConnection } from './model'
import { openEnvironmentRpcSession, type EnvironmentRpcSession, type WebSocketLike } from './session'
import { applyShellStreamEventsWithStatus, normalizeShellSnapshot } from './shellReducer'
import { EnvironmentShellController } from './shellState'
import { EnvironmentSupervisor } from './supervisor'

class FakeWs implements WebSocketLike {
  readyState = 1
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { readonly data: unknown }) => void) | null = null
  onclose: ((ev: { readonly code?: number; readonly reason?: string }) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  readonly sent: Array<Record<string, unknown>> = []

  send(data: string): void {
    this.sent.push(JSON.parse(data) as Record<string, unknown>)
  }

  receive(frame: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(frame) })
  }

  close(): void {
    this.readyState = 3
  }
}

describe('Rust Host-Core & Peer-Handoff Wire Compatibility Normalizers', () => {
  it('normalizes flat Rust KivioLinkHostSnapshot and PreviewTunnelInfo shapes seamlessly', () => {
    const flatRustHostSnap = {
      environmentId: 'env-host-1',
      hostKeyThumbprint: 'hk-thumb-1',
      enabled: true,
      linked: true,
      tunnelConnected: true,
      tunnelGeneration: 3,
      relayUrl: 'https://api.eastforceglobal.com/kivio-link',
      cloudUserId: 'user-99',
      endpoint: {
        httpBaseUrl: 'https://api.eastforceglobal.com/kivio-link/t/env-host-1/',
        wsBaseUrl: 'wss://api.eastforceglobal.com/kivio-link/t/env-host-1/',
      },
      label: 'Studio Mac',
      requireConnectDeviceApproval: true,
      holdWebhooksWhileOffline: true,
      notificationsEnabled: false,
      pendingHostRequest: null,
      approvedDevices: [
        {
          thumbprint: 'tp-approved-1',
          verificationCode: 'ABCD-2345',
          label: 'iPhone',
          approvedAt: 1_700_000_000_000,
          lastSeenAt: 1_700_000_100_000,
        },
      ],
      pendingDeviceApprovals: [
        {
          thumbprint: 'tp-pending-2',
          verificationCode: 'WXYZ-6789',
          label: 'iPad',
          requestedAt: 1_700_000_050_000,
          expiresAt: 1_700_000_950_000,
        },
      ],
      lastError: null,
    }

    const normalized = normalizeKivioLinkHostSnapshot(flatRustHostSnap)
    expect(normalized.config.enabled).toBe(true)
    expect(normalized.config.requireConnectDeviceApproval).toBe(true)
    expect(normalized.config.holdWebhooksWhileOffline).toBe(true)
    expect(normalized.config.relayUrl).toBe('https://api.eastforceglobal.com/kivio-link')
    expect(normalized.tunnelEndpoint?.httpBaseUrl).toContain('/t/env-host-1/')
    expect(normalized.approvedDevices[0]?.proofKeyThumbprint).toBe('tp-approved-1')
    expect(normalized.pendingDevices[0]?.proofKeyThumbprint).toBe('tp-pending-2')

    const rustTunnel = normalizeDesktopPreviewTunnelInfo({
      tunnelId: 'tun-1',
      environmentId: 'env-host-1',
      mode: 'socks5',
      localPort: 10809,
      remotePort: 3000,
      localUrl: '127.0.0.1:10809',
    })
    expect(rustTunnel.localSocksAddr).toBe('127.0.0.1:10809')
    expect(rustTunnel.localPort).toBe(10809)

    const rustTunnelPortOnly = normalizeDesktopPreviewTunnelInfo({
      tunnelId: 'tun-2',
      environmentId: 'env-host-1',
      mode: 'socks5',
      localPort: 10810,
      remotePort: 5173,
    })
    expect(rustTunnelPortOnly.localSocksAddr).toBe('127.0.0.1:10810')
  })

  it('normalizes Rust ShellSnapshot (omitted archivedThreads, array olderSettled.counts, ShellConversationRow flags)', () => {
    const rawRustSnapshot = {
      sequence: 25,
      projects: [{ id: 'p-1', name: 'Kivio', rootPath: '/workspace/kivio' }],
      sets: [],
      bots: [],
      conversations: [
        {
          id: 'c-1',
          projectId: 'p-1',
          title: 'Subagent worker',
          isPinned: true,
          isRunning: true,
          isSubagent: true,
          parentConversationId: 'c-root',
          updatedAt: 1_700_000_000_000,
        },
      ],
      olderSettled: {
        counts: [
          { groupKey: 'p-1', count: 14 },
          { groupKey: 'unassigned', count: 3 },
        ],
      },
    }

    const snap = normalizeShellSnapshot(rawRustSnapshot)
    expect(snap.snapshotSequence).toBe(25)
    expect(snap.archivedThreads).toEqual([])
    expect(snap.projects[0]?.workspaceRoot).toBe('/workspace/kivio')
    expect(snap.threads[0]?.pinned).toBe(true)
    expect(snap.threads[0]?.status).toBe('running')
    expect(snap.threads[0]?.lineage).toEqual({
      rootThreadId: 'c-root',
      parentThreadId: 'c-root',
      relationshipToParent: 'subagent',
    })
    expect(snap.olderSettled?.counts).toEqual({ 'p-1': 14, unassigned: 3 })

    // Applying delta events must never throw even if archivedThreads was omitted upstream
    const applied = applyShellStreamEventsWithStatus(snap, [
      {
        kind: 'thread.patched',
        sequence: 26,
        location: 'active',
        threadId: 'c-1',
        patch: { title: 'Updated subagent' },
      },
    ])
    expect(applied.snapshot.threads[0]?.title).toBe('Updated subagent')
  })

  it('handles host-core WS shell_snapshot, shell_events, shell_changes, shell_ancestor_backfill, shell_event, resumeFrom, and shell_ack', async () => {
    const entry: ConnectionCatalogEntry = {
      target: { kind: 'Direct', environmentId: 'env-rust', label: 'Rust Host', connectionId: 'c1' },
      profile: {
        kind: 'DirectProfile',
        connectionId: 'c1',
        environmentId: 'env-rust',
        label: 'Rust Host',
        httpBaseUrl: 'https://rust.example.com',
        wsBaseUrl: 'wss://rust.example.com',
      },
      enabled: true,
    }
    const prepared: PreparedConnection = {
      environmentId: 'env-rust',
      label: 'Rust Host',
      target: entry.target,
      httpBaseUrl: 'https://rust.example.com',
      socketUrl: 'wss://rust.example.com/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 'tok' },
      descriptor: {
        environmentId: 'env-rust',
        label: 'Rust Host',
        serverVersion: '4.1.0',
        protocolVersion: 1,
        dbMigration: '20261212',
        platform: { os: 'linux', arch: 'x86_64' },
        capabilities: {},
      },
    }

    const frameListeners = new Set<(frame: Record<string, unknown>) => void>()
    const sentFrames: Array<Record<string, unknown>> = []
    let httpShellBody: Record<string, unknown> = {}

    const session: EnvironmentRpcSession = {
      prepared,
      ready: Promise.resolve({ protocolVersion: 1, environmentId: 'env-rust' }),
      closed: new Promise(() => {}),
      getInboundFrames: () => 1,
      isAwaitingReply: () => false,
      updateHttpAuthorization: vi.fn(),
      probe: vi.fn(async () => {}),
      sendFrame: (f) => {
        sentFrames.push(f)
      },
      subscribeFrames: (cb) => {
        frameListeners.add(cb)
        return () => frameListeners.delete(cb)
      },
      onEndpointsReported: () => () => {},
      invokeRpc: vi.fn(async () => ({}) as never),
      fetchAuthorized: vi.fn(async () => new Response(JSON.stringify(httpShellBody), { status: 200 })),
      close: vi.fn(),
    }

    let progressHook!: (p: ConnectionDriverProgress) => void
    let resolveConnect!: (lease: EnvironmentConnectionLease) => void
    const driver: ConnectionDriver = {
      connect: vi.fn((_e, reportProgress) => {
        progressHook = reportProgress
        return new Promise<EnvironmentConnectionLease>((resolve) => {
          resolveConnect = resolve
        })
      }),
      preflight: vi.fn(async () => 'ready' as const),
      checkHost: vi.fn(async () => 'answered' as const),
    }

    const nowMs = 1_700_000_000_000
    const supervisor = new EnvironmentSupervisor({ entry, driver, now: () => nowMs })
    const controller = new EnvironmentShellController({
      environmentId: 'env-rust',
      supervisor,
      now: () => nowMs,
      cache: {
        load: async () => ({
          snapshot: normalizeShellSnapshot({ sequence: 10, conversations: [] }),
          origin: {
            serverVersion: '4.1.0',
            databaseMigration: '20261212',
            omitIdleSubagents: true,
            omitOlderSettled: true,
            snapshotAt: nowMs - 5_000,
          },
        }),
        save: async () => {},
      },
    })
    await controller.init()

    progressHook({ stage: 'synchronizing', prepared, session })
    resolveConnect({ prepared, session, cleanup: () => {}, refusedRouteIds: [] })
    await new Promise((r) => setTimeout(r, 0))

    // Outbound subscribe_shell MUST send both resumeFrom and afterSequence!
    expect(sentFrames[0]).toMatchObject({
      type: 'subscribe_shell',
      resumeFrom: 10,
      afterSequence: 10,
    })

    // 1. Push Rust `shell_snapshot`
    for (const cb of frameListeners) {
      cb({
        type: 'shell_snapshot',
        synchronized: true,
        snapshot: {
          sequence: 20,
          projects: [{ id: 'p-1', name: 'Repo', rootPath: '/repo' }],
          conversations: [{ id: 'c-1', title: 'Initial', isPinned: false, isRunning: false }],
          olderSettled: { counts: [{ groupKey: 'p-1', count: 5 }] },
        },
      })
    }
    expect(controller.getState().status).toBe('live')
    expect(controller.getState().snapshot?.snapshotSequence).toBe(20)
    expect(sentFrames.some((f) => f.type === 'shell_ack' && f.sequence === 20)).toBe(true)

    // 2. Push Rust `shell_events` (`ShellStoredEvent[]`) + `shell_ancestor_backfill` + `shell_event`
    for (const cb of frameListeners) {
      cb({
        type: 'shell_events',
        events: [
          {
            sequence: 21,
            aggregateKind: 'conversation',
            aggregateId: 'c-2',
            eventType: 'conversation.upserted',
            payload: { title: 'From StoredEvent', isRunning: true },
          },
        ],
      })
      cb({
        type: 'shell_ancestor_backfill',
        sequence: 22,
        ancestors: [{ id: 'c-parent', title: 'Parent Thread', isPinned: true }],
      })
      cb({
        type: 'shell_event',
        event: {
          sequence: 23,
          aggregateKind: 'conversation',
          aggregateId: 'c-1',
          eventType: 'conversation.deleted',
          payload: null,
        },
      })
    }
    const threadsAfterEvents = controller.getState().snapshot?.threads ?? []
    expect(threadsAfterEvents.map((t) => t.id)).toEqual(['c-2', 'c-parent'])

    // 3. Push Rust `shell_changes` (`ShellResolvedChangeRow[]`)
    for (const cb of frameListeners) {
      cb({
        type: 'shell_changes',
        rows: [
          {
            aggregateKind: 'conversation',
            aggregateId: 'c-3',
            sequence: 24,
            deleted: false,
            row: { title: 'From ChangeRow', isPinned: true },
          },
        ],
      })
    }
    expect(controller.getState().snapshot?.threads.some((t) => t.id === 'c-3')).toBe(true)

    // 4. HTTP `/api/v1/shell` with Rust `mode: 'changes', rows: [...]` and `mode: 'events', events: [...]`
    httpShellBody = {
      mode: 'changes',
      sequence: 25,
      rows: [
        {
          aggregateKind: 'conversation',
          aggregateId: 'c-4',
          sequence: 25,
          deleted: false,
          row: { title: 'From HTTP rows' },
        },
      ],
    }
    await controller.syncViaHttp(session)
    expect(controller.getState().snapshot?.threads.some((t) => t.id === 'c-4')).toBe(true)

    httpShellBody = {
      mode: 'events',
      sequence: 26,
      events: [
        {
          sequence: 26,
          aggregateKind: 'conversation',
          aggregateId: 'c-5',
          eventType: 'upserted',
          payload: { title: 'From HTTP events' },
        },
      ],
    }
    await controller.syncViaHttp(session)
    expect(controller.getState().snapshot?.threads.some((t) => t.id === 'c-5')).toBe(true)

    supervisor.dispose()
  })

  it('sends probeId + id on probe() and normalizes PeerRelaySnapshot historyCursor & timestamp', async () => {
    const ws = new FakeWs()
    const auth = new EnvironmentAuthorizationService({ vault: createMemoryCredentialVault() })
    const prepared: PreparedConnection = {
      environmentId: 'env-p',
      label: 'Probe Host',
      target: { kind: 'Direct', environmentId: 'env-p', label: 'Probe Host', connectionId: 'c1' },
      httpBaseUrl: 'https://probe.example.com',
      socketUrl: 'wss://probe.example.com/ws/v1',
      httpAuthorization: { kind: 'Bearer', token: 't' },
      descriptor: {
        environmentId: 'env-p',
        label: 'Probe Host',
        serverVersion: '4.1.0',
        protocolVersion: 1,
        platform: { os: 'linux', arch: 'x86_64' },
        capabilities: { wsAckWindow: 2 },
      },
    }
    const rpcSession = openEnvironmentRpcSession({
      prepared,
      auth,
      createWebSocket: () => ws,
    })
    ws.onopen?.({})

    const p = rpcSession.probe()
    const outboundProbe = ws.sent[ws.sent.length - 1]!
    expect(outboundProbe.id).toBeTruthy()
    expect(outboundProbe.probeId).toBe(outboundProbe.id)
    ws.receive({ type: 'probe_ack', probeId: outboundProbe.probeId })
    await p

    // Sliding window of 2 emits shell_ack with sequence on 2nd shell frame
    ws.receive({ type: 'shell_event', event: { sequence: 101 } })
    ws.receive({ type: 'shell_event', event: { sequence: 102 } })
    expect(ws.sent.some((f) => f.type === 'shell_ack' && f.sequence === 102)).toBe(true)
    rpcSession.close()

    const relaySnap = normalizePeerRelaySnapshot({
      threadId: 't-1',
      title: 'Peer Thread',
      historyCursor: 'cursor-older-9',
      hasMoreHistory: true,
      messages: [{ id: 'm-1', role: 'assistant', content: 'Hi', timestamp: 1_700_000_000 }],
    })
    expect(relaySnap.nextHistoryCursor).toBe('cursor-older-9')
    expect(relaySnap.messages[0]?.createdAt).toBe(1_700_000_000)
  })
})
