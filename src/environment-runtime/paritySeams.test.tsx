// @vitest-environment jsdom
import { render, screen, waitFor } from '@testing-library/react'
import { Channel, convertFileSrc, invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installRemoteTauriBridge } from '../api/remoteBridge'
import { RemoteWebGate } from '../RemoteWebGate'
import {
  applyShellStreamEventsWithStatus,
  createMemoryCredentialVault,
  createRegistrySessionSource,
  EnvironmentAuthorizationService,
  EnvironmentRegistry,
  getSharedEnvironmentRegistry,
  installDesktopMultiEnvironmentBridge,
  normalizeShellStoredEvent,
  resetDpopKeyCacheForTest,
  resetServerClocksForTest,
  resetSharedEnvironmentRegistryForTest,
  resetSignedEnvironmentAssetCacheForTest,
  resolveSignedEnvironmentAssetUrl,
  type ShellSnapshot,
} from './public/index'

function jsonResponse(body: unknown, status = 200, extraHeaders?: Record<string, string>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: {
      'Content-Type': 'application/json',
      'X-Kivio-Server-Time-Ms': String(Date.now()),
      ...extraHeaders,
    },
  })
}

class MockEnvironmentWebSocket {
  static readonly CONNECTING = 0
  static readonly OPEN = 1
  static readonly CLOSING = 2
  static readonly CLOSED = 3
  static readonly instances: MockEnvironmentWebSocket[] = []

  readyState = MockEnvironmentWebSocket.CONNECTING
  onopen: ((ev: unknown) => void) | null = null
  onmessage: ((ev: { data: unknown }) => void) | null = null
  onerror: ((ev: unknown) => void) | null = null
  onclose: ((ev: { code: number; reason: string }) => void) | null = null
  readonly sent: Array<Record<string, unknown>> = []
  readonly url: string

  constructor(url: string | URL) {
    this.url = String(url)
    MockEnvironmentWebSocket.instances.push(this)
    const parsed = new URL(this.url, 'http://localhost')
    const envId = parsed.host.includes('host-b') ? 'env-host-b' : 'env-host-a'
    queueMicrotask(() => {
      if (this.readyState !== MockEnvironmentWebSocket.CONNECTING) return
      this.readyState = MockEnvironmentWebSocket.OPEN
      this.onopen?.({})
      this.deliver({
        type: 'hello',
        protocolVersion: 1,
        sessionId: `sess-${envId}`,
        serverTimeMs: Date.now(),
        environmentId: envId,
        ackWindow: 32,
      })
    })
  }

  send(raw: string): void {
    const parsed = JSON.parse(raw) as Record<string, unknown>
    this.sent.push(parsed)
    if (parsed.type === 'subscribe_shell') {
      queueMicrotask(() => {
        this.deliver({
          type: 'shell_snapshot',
          mode: 'snapshot',
          sequence: 5,
          snapshot: {
            snapshotSequence: 5,
            projects: [],
            sets: [],
            bots: [],
            threads: [],
            archivedThreads: [],
            olderSettled: { beforeUpdatedAt: 0, asOfSequence: 5, counts: [] },
          },
        })
      })
    }
  }

  deliver(frame: Record<string, unknown>): void {
    this.onmessage?.({ data: JSON.stringify(frame) })
  }

  close(code = 1000, reason = ''): void {
    this.readyState = MockEnvironmentWebSocket.CLOSED
    this.onclose?.({ code, reason })
  }
}

describe('Multi-device production parity seams', () => {
  const fetchMock = vi.fn<(input: RequestInfo | URL, init?: RequestInit) => Promise<Response>>()
  const cleanupFns: Array<() => void | Promise<void>> = []

  beforeEach(() => {
    localStorage.clear()
    resetDpopKeyCacheForTest()
    resetServerClocksForTest()
    resetSignedEnvironmentAssetCacheForTest()
    resetSharedEnvironmentRegistryForTest()
    MockEnvironmentWebSocket.instances.length = 0
    fetchMock.mockReset()
    vi.stubGlobal('fetch', fetchMock)
    vi.stubGlobal('WebSocket', MockEnvironmentWebSocket)
    window.history.replaceState(null, '', '/')
  })

  afterEach(async () => {
    while (cleanupFns.length > 0) {
      await cleanupFns.pop()?.()
    }
    document.querySelector('meta[name="kivio-remote-web"]')?.remove()
    delete document.documentElement.dataset.remoteWeb
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__')
    Reflect.deleteProperty(window, '__TAURI_EVENT_PLUGIN_INTERNALS__')
    resetSharedEnvironmentRegistryForTest()
    resetSignedEnvironmentAssetCacheForTest()
    vi.unstubAllGlobals()
  })

  it('executes ES256 DPoP #pair= exchange on same-origin Remote Web, wipes URL fragment, uses single ws-ticket, and attaches X-Kivio-Command-Id on mutating RPCs', async () => {
    document.head.insertAdjacentHTML('beforeend', '<meta name="kivio-remote-web" content="1">')
    window.history.replaceState(null, '', '/?lang=en#pair=PAIRCODE999')

    const observedRequests: Array<{ url: string; method: string; headers: Headers; body?: string }> = []
    let issuedTickets = 0
    const consumedTickets = new Set<string>()

    fetchMock.mockImplementation(async (input, init) => {
      const url = String(input)
      const method = (init?.method ?? 'GET').toUpperCase()
      const headers = new Headers(init?.headers)
      const body = typeof init?.body === 'string' ? init.body : undefined
      observedRequests.push({ url, method, headers, body })

      const path = new URL(url, window.location.origin).pathname
      if (path === '/api/v1/descriptor') {
        return jsonResponse({
          environmentId: 'env-host-a',
          label: 'Studio Mac',
          serverVersion: '4.0.7',
          capabilities: { accessTokenRenewal: true, shellThreadFamilies: true },
        })
      }
      if (path === '/oauth/token') {
        expect(headers.get('dpop')).toBeTruthy()
        return jsonResponse({
          access_token: 'dpop-access-token-a',
          token_type: 'DPoP',
          expires_in: 86_400,
        })
      }
      if (path === '/api/v1/auth/ws-ticket') {
        expect(headers.get('authorization')).toBe('DPoP dpop-access-token-a')
        expect(headers.get('dpop')).toBeTruthy()
        issuedTickets += 1
        return jsonResponse({ ticket: `single-use-ticket-${issuedTickets}`, expiresInSec: 30 })
      }
      if (path === '/api/v1/rpc') {
        expect(headers.get('authorization')).toBe('DPoP dpop-access-token-a')
        expect(headers.get('dpop')).toBeTruthy()
        const rpc = JSON.parse(body ?? '{}') as { cmd: string; args?: Record<string, unknown> }
        if (rpc.cmd === 'create_html_preview') {
          return jsonResponse('preview-tok-1', 200, { 'x-kivio-command-sequence': '11' })
        }
        if (rpc.cmd === 'bots_open_page_preview') {
          return jsonResponse({ id: 'bot-preview-tok', url: 'kivio-preview://localhost/bot-preview-tok' })
        }
        if (rpc.cmd === 'remote_sign_asset_url') {
          const p = String(rpc.args?.path ?? '')
          return jsonResponse({
            url: `/api/v1/preview/signed/hmac-${encodeURIComponent(p)}`,
            relativeUrl: `/api/v1/preview/signed/hmac-${encodeURIComponent(p)}`,
            expiresAt: Date.now() + 1_800_000,
            fileName: 'preview.html',
          })
        }
        return jsonResponse({ ok: true, cmd: rpc.cmd })
      }
      throw new Error(`Unexpected request to ${method} ${url}`)
    })

    const onAuthenticated = vi.fn(async () => {
      // Read-only RPC must NOT carry X-Kivio-Command-Id
      await invoke('chat_get_conversations', { limit: 10 })
      // Mutating RPC MUST carry X-Kivio-Command-Id + Authorization: DPoP
      await invoke('chat_update_conversation', { conversationId: 'conv_1', title: 'Renamed' })
      // HTML preview RPC must pre-warm 30m-bucketed signed preview URL
      const previewId = await invoke<string>('create_html_preview', { html: '<p>hi</p>' })
      expect(convertFileSrc(previewId, 'kivio-preview')).toContain(
        '/api/v1/preview/signed/hmac-preview%3Apreview-tok-1',
      )
      const botPreview = await invoke<{ id: string }>('bots_open_page_preview', {
        botId: 'bot-1',
        pageId: 'notes',
      })
      expect(convertFileSrc(botPreview.id, 'kivio-preview')).toContain(
        '/api/v1/preview/signed/hmac-preview%3Abot-preview-tok',
      )
    })

    const view = render(
      <RemoteWebGate onAuthenticated={onAuthenticated}>
        <div data-testid="workbench-ready">Workbench Ready</div>
      </RemoteWebGate>,
    )
    cleanupFns.push(() => view.unmount())

    // `#pair=` fragment must be wiped synchronously via history.replaceState before network I/O
    expect(window.location.hash).toBe('')

    await waitFor(() => {
      expect(screen.getByTestId('workbench-ready')).toBeTruthy()
    })
    expect(onAuthenticated).toHaveBeenCalledTimes(1)

    // Verify legacy `/api/v1/auth/login` cookie endpoint was NEVER called
    expect(observedRequests.some((r) => r.url.includes('/auth/login'))).toBe(false)
    expect(observedRequests.some((r) => r.url.endsWith('/oauth/token'))).toBe(true)

    // Verify single-use 30s ws-ticket was minted and consumed ONCE (no duplicate bridge socket!)
    expect(issuedTickets).toBe(1)
    expect(MockEnvironmentWebSocket.instances).toHaveLength(1)
    const wsUrl = new URL(MockEnvironmentWebSocket.instances[0]!.url)
    const wsTicket = wsUrl.searchParams.get('ticket')!
    expect(wsTicket).toBe('single-use-ticket-1')
    expect(wsUrl.searchParams.get('dpop')).toBeTruthy()
    consumedTickets.add(wsTicket)
    expect(consumedTickets.size).toBe(1)

    const rpcCalls = observedRequests.filter((r) => r.url.endsWith('/api/v1/rpc'))
    const readCall = rpcCalls.find((r) => r.body?.includes('chat_get_conversations'))!
    const writeCall = rpcCalls.find((r) => r.body?.includes('chat_update_conversation'))!
    expect(readCall.headers.get('x-kivio-command-id')).toBeNull()
    expect(writeCall.headers.get('x-kivio-command-id')).toMatch(/^[0-9a-f-]{36}$|^cmd-/i)
  })

  it('switches active environments dynamically on Remote Web and Desktop, routing RPCs, events, and 30m-bucketed signed asset URLs to the selected target', async () => {
    const rpcByHost: Array<{ host: string; cmd: string; commandId: string | null }> = []

    fetchMock.mockImplementation(async (input, init) => {
      const parsed = new URL(String(input))
      const host = parsed.origin
      const envId = host.includes('host-b') ? 'env-host-b' : 'env-host-a'
      const headers = new Headers(init?.headers)

      if (parsed.pathname === '/api/v1/descriptor') {
        return jsonResponse({
          environmentId: envId,
          label: envId === 'env-host-b' ? 'Linux GPU Box' : 'MacBook Pro',
          serverVersion: '4.0.7',
          capabilities: { accessTokenRenewal: true },
        })
      }
      if (parsed.pathname === '/oauth/token') {
        return jsonResponse({
          access_token: `tok-${envId}`,
          token_type: 'DPoP',
          expires_in: 86_400,
        })
      }
      if (parsed.pathname === '/api/v1/auth/ws-ticket') {
        return jsonResponse({ ticket: `ticket-${envId}`, expiresInSec: 30 })
      }
      if (parsed.pathname === '/api/v1/rpc') {
        const body = JSON.parse(String(init?.body ?? '{}')) as {
          cmd: string
          args?: Record<string, unknown>
        }
        rpcByHost.push({
          host,
          cmd: body.cmd,
          commandId: headers.get('x-kivio-command-id'),
        })
        if (body.cmd === 'remote_sign_asset_url') {
          return jsonResponse({
            url: `/api/v1/assets/signed-${envId}/diagram.png`,
            relativeUrl: `/api/v1/assets/signed-${envId}/diagram.png`,
            expiresAt: Date.now() + 1_800_000,
            fileName: 'diagram.png',
          })
        }
        return jsonResponse({ servedBy: envId })
      }
      throw new Error(`Unhandled URL ${parsed.toString()}`)
    })

    const vault = createMemoryCredentialVault()
    const auth = new EnvironmentAuthorizationService({
      vault,
      getCloudSession: () => null,
      clientLabel: 'Test Client',
    })
    const registry = new EnvironmentRegistry({ vault, auth })
    cleanupFns.push(() => registry.dispose())
    await registry.start()

    await registry.pairDirectEnvironment({
      httpBaseUrl: 'http://host-a.local:3773',
      pairingCode: 'CODE-A',
    })
    await registry.pairDirectEnvironment({
      httpBaseUrl: 'http://host-b.local:3773',
      pairingCode: 'CODE-B',
    })
    registry.setActiveEnvironment('env-host-a')

    await waitFor(() => {
      expect(registry.getSupervisor('env-host-a')?.getSession()).not.toBeNull()
      expect(registry.getSupervisor('env-host-b')?.getSession()).not.toBeNull()
    })

    const sessionSource = createRegistrySessionSource(registry)
    const stopBridge = installRemoteTauriBridge({
      onStatusChange: () => {},
      onRevoked: () => {},
      sessionSource,
    })
    const onConvsChanged = vi.fn()
    const stopListen = await listen('chat-conversations-changed', onConvsChanged).catch(error => {
      stopBridge()
      throw error
    })
    let remoteBridgeStopped = false
    const stopRemoteBridge = async () => {
      if (remoteBridgeStopped) return
      remoteBridgeStopped = true
      try {
        await stopListen()
      } finally {
        stopBridge()
      }
    }
    cleanupFns.push(stopRemoteBridge)

    const channelEvents: unknown[] = []
    const ch = new Channel((msg) => channelEvents.push(msg))
    await invoke('chat_protocol_subscribe', { channel: ch, conversationId: 'conv_a' })

    // 1. Active = env-host-a
    await expect(invoke('chat_create_conversation', { title: 'On A' })).resolves.toEqual({
      servedBy: 'env-host-a',
    })
    const signedOnA = await resolveSignedEnvironmentAssetUrl('conversations/conv_a/attachments/diagram.png', {
      registry,
    })
    expect(signedOnA).toBe('http://host-a.local:3773/api/v1/assets/signed-env-host-a/diagram.png')
    expect(convertFileSrc('conversations/conv_a/attachments/diagram.png')).toBe(signedOnA)

    // 2. Switch active environment to env-host-b -> live re-route of RPCs, ShellStream events & signed assets!
    registry.setActiveEnvironment('env-host-b')
    expect(onConvsChanged).toHaveBeenCalled()

    await expect(invoke('chat_create_conversation', { title: 'On B' })).resolves.toEqual({
      servedBy: 'env-host-b',
    })
    const signedOnB = await resolveSignedEnvironmentAssetUrl('conversations/conv_b/attachments/diagram.png', {
      registry,
    })
    expect(signedOnB).toBe('http://host-b.local:3773/api/v1/assets/signed-env-host-b/diagram.png')
    expect(convertFileSrc('conversations/conv_b/attachments/diagram.png')).toBe(signedOnB)

    // Deliver a live ShellStream `shell_event` from host-b's socket and confirm UI refresh event fires
    const prevChangedCount = onConvsChanged.mock.calls.length
    const socketB = MockEnvironmentWebSocket.instances.find((s) => s.url.includes('host-b'))!
    socketB.deliver({
      type: 'shell_event',
      sequence: 6,
      event: {
        sequence: 6,
        aggregateKind: 'conversation',
        aggregateId: 'conv_b',
        eventType: 'conversation.updated',
        payload: { id: 'conv_b', title: 'Updated on B', createdAt: 100, updatedAt: 200 },
      },
    })
    expect(onConvsChanged.mock.calls.length).toBeGreaterThan(prevChangedCount)

    expect(rpcByHost.filter((c) => c.cmd === 'chat_create_conversation')).toEqual([
      {
        host: 'http://host-a.local:3773',
        cmd: 'chat_create_conversation',
        commandId: expect.stringMatching(/^[0-9a-f-]{36}$|^cmd-/i),
      },
      {
        host: 'http://host-b.local:3773',
        cmd: 'chat_create_conversation',
        commandId: expect.stringMatching(/^[0-9a-f-]{36}$|^cmd-/i),
      },
    ])

    // 3. Also verify Desktop __TAURI_INTERNALS__ wrapper routes local vs remote cleanly
    await stopRemoteBridge()
    delete document.documentElement.dataset.remoteWeb

    const localInvokes: string[] = []
    let nextCbId = 1
    Object.defineProperty(window, '__TAURI_INTERNALS__', {
      configurable: true,
      value: {
        invoke: async (cmd: string) => {
          localInvokes.push(cmd)
          if (cmd === 'kivio_primary_local_info') {
            return {
              environmentId: 'env-local-mac',
              label: 'Local Mac',
              httpBaseUrl: 'http://127.0.0.1:3773',
              wsBaseUrl: 'ws://127.0.0.1:3773',
              bearerToken: 'local-admin-tok',
              reusedDaemon: false,
            }
          }
          if (cmd === 'kivio_client_store_read') return null
          if (cmd === 'kivio_client_store_write') return null
          return { servedBy: 'local-tauri' }
        },
        convertFileSrc: (p: string) => `asset://localhost/${encodeURIComponent(p)}`,
        transformCallback: () => nextCbId++,
        unregisterCallback: () => {},
      },
    })

    const desktopRegistry = getSharedEnvironmentRegistry()
    const stopDesktopBridge = installDesktopMultiEnvironmentBridge(desktopRegistry)
    cleanupFns.push(stopDesktopBridge)
    await desktopRegistry.start()

    // While PrimaryLocal is active, workspace RPCs stay 100% local in-process
    await expect(invoke('chat_get_conversations', { limit: 5 })).resolves.toEqual({
      servedBy: 'local-tauri',
    })

    // Pair & switch Desktop active environment to remote host-b -> workspace RPCs route to host-b,
    // while local host commands (`kivio_link_host_snapshot`) STILL stay on local Tauri!
    await desktopRegistry.pairDirectEnvironment({
      httpBaseUrl: 'http://host-b.local:3773',
      pairingCode: 'CODE-B2',
    })
    await waitFor(() => {
      expect(desktopRegistry.getSupervisor('env-host-b')?.getSession()).not.toBeNull()
    })
    desktopRegistry.setActiveEnvironment('env-host-b')

    await expect(invoke('chat_get_conversations', { limit: 5 })).resolves.toEqual({
      servedBy: 'env-host-b',
    })
    await expect(invoke('kivio_link_host_snapshot')).resolves.toEqual({
      servedBy: 'local-tauri',
    })
  })

  it('preserves existing thread titles on partial ShellStoredEvents and maps delete commands to thread.removed', () => {
    const initialSnapshot: ShellSnapshot = {
      snapshotSequence: 1,
      projects: [],
      sets: [],
      bots: [],
      threads: [
        {
          id: 'conv_keep_title',
          title: 'Important Architecture Thread',
          projectId: 'proj_1',
          setId: null,
          botId: null,
          status: 'idle',
          pinned: false,
          archived: false,
          unread: false,
          createdAt: 1_700_000_000_000,
          updatedAt: 1_700_000_010_000,
        },
      ],
      archivedThreads: [],
      olderSettled: { before: 0, asOfSequence: 1, counts: {} },
    }

    const runStartedDelta = normalizeShellStoredEvent({
      sequence: 2,
      aggregateKind: 'conversation',
      aggregateId: 'conv_keep_title',
      eventType: 'conversation.run_started',
      payload: {
        id: 'conv_keep_title',
        isRunning: true,
        status: 'running',
        updatedAt: 1_700_000_020,
      },
    })!
    expect(runStartedDelta.kind).toBe('thread.patched')

    const bareCommandDelta = normalizeShellStoredEvent({
      sequence: 3,
      aggregateKind: 'conversation',
      aggregateId: 'conv_keep_title',
      eventType: 'chat_update_conversation',
      payload: {
        commandType: 'chat_update_conversation',
        aggregateId: 'conv_keep_title',
      },
    })!
    expect(bareCommandDelta.kind).toBe('cursor')

    const afterPatch = applyShellStreamEventsWithStatus(initialSnapshot, [
      runStartedDelta,
      bareCommandDelta,
    ])
    expect(afterPatch.snapshot.threads[0]?.title).toBe('Important Architecture Thread')
    expect(afterPatch.snapshot.threads[0]?.status).toBe('running')

    const deletedDelta = normalizeShellStoredEvent({
      sequence: 4,
      aggregateKind: 'conversation',
      aggregateId: 'conv_keep_title',
      eventType: 'chat_delete_conversation',
      payload: {
        commandType: 'chat_delete_conversation',
        aggregateId: 'conv_keep_title',
      },
    })!
    expect(deletedDelta).toEqual({
      kind: 'thread.removed',
      sequence: 4,
      threadId: 'conv_keep_title',
    })
  })
})
