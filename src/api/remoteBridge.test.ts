// @vitest-environment jsdom
import { Channel, convertFileSrc, invoke } from '@tauri-apps/api/core'
import { getVersion } from '@tauri-apps/api/app'
import { emit, listen } from '@tauri-apps/api/event'
import { open } from '@tauri-apps/plugin-dialog'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import {
  checkRemoteSession, installRemoteTauriBridge, isRemoteWebDocument, isRemoteWebSession,
  loginRemote, logoutRemote, takeRemotePairingCode,
} from './remoteBridge'

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

class TestSocket {
  static readonly OPEN = 1
  static readonly instances: TestSocket[] = []
  readyState = 0
  onopen?: () => void
  onclose?: (event: { code: number }) => void
  onmessage?: (event: { data: string }) => void
  readonly sent: unknown[] = []

  constructor(readonly url: URL) {
    TestSocket.instances.push(this)
  }

  open() {
    this.readyState = TestSocket.OPEN
    this.onopen?.()
    this.deliver({ type: 'hello' })
  }

  send(frame: string) {
    this.sent.push(JSON.parse(frame))
  }

  deliver(frame: unknown) {
    this.onmessage?.({ data: JSON.stringify(frame) })
  }

  close(code = 1000) {
    this.readyState = 3
    this.onclose?.({ code })
  }
}

const fetchMock = vi.fn<(path: string, options?: RequestInit) => Promise<Response>>()
let dispose: (() => void) | undefined

beforeEach(() => {
  window.history.replaceState(null, '', '/')
  document.head.insertAdjacentHTML('beforeend', '<meta name="kivio-remote-web" content="1">')
  TestSocket.instances.length = 0
  fetchMock.mockReset()
  fetchMock.mockImplementation(async (path) => {
    if (path === '/api/v1/health') return json({ version: '4.0.7' })
    if (path === '/api/v1/auth/me' || path === '/api/v1/auth/logout') return new Response(null, { status: 204 })
    if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
    return json(null)
  })
  vi.stubGlobal('fetch', fetchMock)
  vi.stubGlobal('WebSocket', TestSocket)
})

afterEach(() => {
  dispose?.()
  dispose = undefined
  document.querySelector('meta[name="kivio-remote-web"]')?.remove()
  delete document.documentElement.dataset.remoteWeb
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

async function startBridge() {
  const onStatusChange = vi.fn()
  const onRevoked = vi.fn()
  dispose = installRemoteTauriBridge({ onStatusChange, onRevoked })
  await vi.waitFor(() => expect(TestSocket.instances).toHaveLength(1))
  return { socket: TestSocket.instances[0], onRevoked, onStatusChange }
}

describe('Remote Web Tauri bridge', () => {
  it('detects the gateway document and removes a pairing code before making requests', async () => {
    window.history.replaceState(null, '', '/?language=en#pair=code%2B123')
    expect(isRemoteWebDocument()).toBe(true)
    expect(takeRemotePairingCode()).toBe('code+123')
    expect(window.location.pathname + window.location.search + window.location.hash).toBe('/?language=en')
    expect(fetchMock).not.toHaveBeenCalled()
    expect(takeRemotePairingCode()).toBeNull()
    window.history.replaceState(null, '', '/#chat/settings?tab=remote')
    expect(takeRemotePairingCode()).toBeNull()
    expect(window.location.hash).toBe('#chat/settings?tab=remote')
    document.querySelector('meta[name="kivio-remote-web"]')?.remove()
    expect(isRemoteWebDocument()).toBe(false)
  })

  it('uses the cookie session and keeps pairing credentials in the login POST', async () => {
    fetchMock.mockImplementationOnce(async () => json({ version: '4.0.7' }))
      .mockImplementationOnce(async () => json({ error: 'No session' }, 401))
    await expect(checkRemoteSession()).resolves.toBe(false)
    await loginRemote('demo-code', 'Browser')
    expect(fetchMock).toHaveBeenCalledWith('/api/v1/auth/login', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
      headers: new Headers({ 'X-Remote-Client': '1', 'Content-Type': 'application/json' }),
      body: JSON.stringify({ credential: 'demo-code', deviceLabel: 'Browser' }),
    }))
    await expect(checkRemoteSession()).resolves.toBe(true)
    await logoutRemote()
    expect(fetchMock).toHaveBeenLastCalledWith('/api/v1/auth/logout', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
    }))
  })

  it('supports the real window, app and dialog SDKs and maps native file URLs', async () => {
    window.history.replaceState(null, '', '/#translator')
    await checkRemoteSession()
    await startBridge()
    expect(isRemoteWebDocument()).toBe(false)
    expect(document.documentElement.dataset.remoteWeb).toBe('1')
    expect(window.location.hash).toBe('#chat')
    const win = getCurrentWindow()
    expect(win.label).toBe('chat')
    await win.setTitle('Kivio · Browser')
    expect(document.title).toBe('Kivio · Browser')
    await expect(win.innerSize()).resolves.toMatchObject({ width: window.innerWidth, height: window.innerHeight })
    await expect(win.scaleFactor()).resolves.toBe(window.devicePixelRatio || 1)
    await expect(win.isMaximized()).resolves.toBe(false)
    await expect(win.theme()).resolves.toBe('light')
    await expect(win.startDragging()).resolves.toBeNull()
    await expect(invoke('chat_window_set_opaque', { opaque: true })).resolves.toBeNull()
    await expect(invoke('chat_window_apply_mica', { dark: false })).resolves.toBe(false)
    await expect(invoke('chat_take_external_sends', { ownerId: 'browser' })).resolves.toEqual({
      success: true,
      requests: [],
      pendingLeased: false,
    })
    await expect(invoke('chat_ack_external_send', { ownerId: 'browser', requestId: 'req-1' })).resolves.toEqual({ success: true })
    await expect(invoke('chat_renew_external_sends', { ownerId: 'browser' })).resolves.toEqual({ success: true, renewed: 0 })
    await expect(invoke('chat_release_external_sends', { ownerId: 'browser' })).resolves.toEqual({ success: true })
    await expect(open({ directory: true })).resolves.toBeNull()
    expect(isRemoteWebSession()).toBe(true)
    await expect(getVersion()).resolves.toBe('4.0.7')
    expect(convertFileSrc('/app data/测试.png')).toBe('/api/v1/asset?path=%2Fapp%20data%2F%E6%B5%8B%E8%AF%95.png')
    expect(convertFileSrc('render/conv_1/view-id', 'kivio-preview'))
      .toBe('/api/v1/preview?path=render%2Fconv_1%2Fview-id')
    expect(fetchMock.mock.calls.some(([url]) => url.endsWith('/rpc'))).toBe(false)
  })

  it('relays subscribed events through the SDK and sends a single unlisten for the last handler', async () => {
    const { socket, onStatusChange } = await startBridge()
    expect(socket.url.pathname + socket.url.search).toBe('/ws/v1?ticket=test-ticket')
    const first = vi.fn()
    const second = vi.fn()
    const stopFirst = await listen('bots-changed', first)
    socket.open()
    expect(onStatusChange).toHaveBeenLastCalledWith('connected')
    const stopSecond = await listen('bots-changed', second)
    expect(socket.sent).toEqual([{ type: 'listen', event: 'bots-changed' }])

    socket.deliver({ type: 'tauri_event', event: 'bots-changed', payload: { count: 2 } })
    expect(first).toHaveBeenCalledWith(expect.objectContaining({ event: 'bots-changed', payload: { count: 2 } }))
    expect(second).toHaveBeenCalledTimes(1)
    await stopFirst()
    await emit('bots-changed', 'local')
    expect(first).toHaveBeenCalledTimes(1)
    expect(second).toHaveBeenLastCalledWith(expect.objectContaining({ payload: 'local' }))
    await stopSecond()
    expect(socket.sent).toEqual([
      { type: 'listen', event: 'bots-changed' }, { type: 'unlisten', event: 'bots-changed' },
    ])
    socket.deliver({ type: 'tauri_event', event: 'bots-changed', payload: 3 })
    expect(second).toHaveBeenCalledTimes(2)
  })

  it('feeds ordered events into real Tauri Channels and resets the protocol after reconnect', async () => {
    const { socket, onStatusChange } = await startBridge()
    vi.useFakeTimers()
    const onEvent = vi.fn()
    const onReset = vi.fn()
    await getCurrentWindow().listen('chat-protocol-channel-reset', onReset)
    const channel = new Channel(onEvent)
    await invoke('chat_protocol_subscribe', { channel, conversationId: 'conv_target' })
    socket.open()
    expect(onReset).not.toHaveBeenCalled()
    const event = { conversationId: 'conv_target', seq: 7 }
    socket.deliver({ type: 'chat_protocol', event })
    socket.deliver({ type: 'chat_protocol', event: { conversationId: 'conv_other' } })
    socket.deliver({ type: 'chat_protocol', event: { ...event, seq: 8 } })
    expect(onEvent.mock.calls).toEqual([[event], [{ ...event, seq: 8 }]])
    await vi.advanceTimersByTimeAsync(25_000)
    expect(socket.sent).toContainEqual({ type: 'ping', ts: expect.any(Number) })
    socket.close()
    expect(onStatusChange).toHaveBeenLastCalledWith('reconnecting')
    await vi.advanceTimersByTimeAsync(999)
    expect(TestSocket.instances).toHaveLength(1)
    await vi.advanceTimersByTimeAsync(1)
    const next = TestSocket.instances[1]
    next.open()
    expect(onReset).toHaveBeenCalledTimes(1)
    expect(next.sent).toContainEqual({ type: 'listen', event: 'chat-protocol-channel-reset' })
    const replacement = vi.fn()
    const newChannel = new Channel(replacement)
    await invoke('chat_protocol_subscribe', { channel: JSON.stringify(newChannel).slice(1, -1) })
    next.deliver({ type: 'chat_protocol', event })
    expect(replacement.mock.calls).toEqual([[event]])
    expect(onEvent).toHaveBeenCalledTimes(2)
  })

  it('posts regular RPCs, preserves Tauri errors and stops reconnects when authentication fails', async () => {
    const { socket, onRevoked } = await startBridge()
    vi.useFakeTimers()
    socket.open()
    fetchMock.mockResolvedValueOnce(json({ rows: [{ id: 'a' }] }))
      .mockResolvedValueOnce(json({ error: { kind: 'version_conflict' } }, 400))
      .mockResolvedValueOnce(json({ error: 'Session revoked' }, 401))
    await expect(invoke('chat_get_conversations', { limit: 1 })).resolves.toEqual({ rows: [{ id: 'a' }] })
    expect(fetchMock).toHaveBeenLastCalledWith('/api/v1/rpc', expect.objectContaining({
      method: 'POST', credentials: 'same-origin',
      headers: new Headers({ 'X-Remote-Client': '1', 'Content-Type': 'application/json' }),
      body: JSON.stringify({ cmd: 'chat_get_conversations', args: { limit: 1 } }),
    }))
    await expect(invoke('save_settings')).rejects.toEqual({ kind: 'version_conflict' })
    await expect(invoke('get_settings')).rejects.toBe('Session revoked')
    expect(onRevoked).toHaveBeenCalledTimes(1)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(TestSocket.instances).toHaveLength(1)
  })

  it('ends the browser session when the host revokes the WebSocket', async () => {
    const { socket, onRevoked } = await startBridge()
    vi.useFakeTimers()
    socket.open()
    socket.deliver({ type: 'session_revoked', reason: 'revoked' })
    expect(onRevoked).toHaveBeenCalledTimes(1)
    expect(socket.readyState).toBe(3)
    await vi.advanceTimersByTimeAsync(30_000)
    expect(TestSocket.instances).toHaveLength(1)
  })

  it('tracks visualViewport metrics on narrow viewports and cleans up on dispose', async () => {
    const originalInnerWidth = window.innerWidth
    const originalInnerHeight = window.innerHeight
    const originalVisualViewport = window.visualViewport
    const listeners = new Map<string, Set<EventListener>>()
    const fakeViewport = {
      width: 390,
      height: 500,
      offsetTop: 12,
      addEventListener: (name: string, fn: EventListener) => {
        const set = listeners.get(name) ?? new Set()
        set.add(fn)
        listeners.set(name, set)
      },
      removeEventListener: (name: string, fn: EventListener) => {
        listeners.get(name)?.delete(fn)
      },
    }
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 390 })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 844 })
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: fakeViewport })
    try {
      await startBridge()
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('500px')
      expect(document.documentElement.style.getPropertyValue('--kv-vvt')).toBe('12px')
      expect(document.documentElement.dataset.keyboardOpen).toBe('1')

      fakeViewport.height = 844
      fakeViewport.offsetTop = 0
      for (const fn of listeners.get('resize') ?? []) fn(new Event('resize'))
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('844px')
      expect(document.documentElement.dataset.keyboardOpen).toBeUndefined()

      dispose?.()
      dispose = undefined
      expect(document.documentElement.style.getPropertyValue('--kv-vvh')).toBe('')
      expect(document.documentElement.style.getPropertyValue('--kv-vvt')).toBe('')
      expect(document.documentElement.dataset.keyboardOpen).toBeUndefined()
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: originalInnerWidth })
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: originalInnerHeight })
      Object.defineProperty(window, 'visualViewport', { configurable: true, value: originalVisualViewport })
    }
  })

  it('probes zombie sockets on foreground resume and refreshes conversations after reconnect', async () => {
    const { socket } = await startBridge()
    vi.useFakeTimers()
    const onConversationsChanged = vi.fn()
    await listen('chat-conversations-changed', onConversationsChanged)
    socket.open()
    expect(onConversationsChanged).not.toHaveBeenCalled()

    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' })
    document.dispatchEvent(new Event('visibilitychange'))
    expect(socket.sent).toContainEqual({ type: 'ping', ts: expect.any(Number) })

    // No pong arrives within 2.5s -> force close and reconnect.
    await vi.advanceTimersByTimeAsync(2500)
    expect(socket.readyState).toBe(3)
    await vi.advanceTimersByTimeAsync(1000)
    expect(TestSocket.instances).toHaveLength(2)
    TestSocket.instances[1].open()
    expect(onConversationsChanged).toHaveBeenCalledTimes(1)
  })

  it('bridges plugin:dialog|open to a browser file picker and uploads images and documents', async () => {
    await startBridge()
    fetchMock.mockImplementation(async (path, options) => {
      if (path === '/api/v1/rpc') {
        const body = JSON.parse(String(options?.body ?? '{}')) as { cmd: string; args?: Record<string, unknown> }
        if (body.cmd === 'chat_save_pasted_image') {
          return json({ success: true, path: '/tmp/kivio-chat-paste/paste-photo.png' })
        }
        if (body.cmd === 'chat_save_pasted_attachment') {
          return json({ success: true, path: '/tmp/kivio-chat-paste/paste-doc.txt' })
        }
      }
      if (path === '/api/v1/auth/ws-ticket') return json({ ticket: 'test-ticket' })
      return json(null)
    })

    const clickSpy = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(function (this: HTMLInputElement) {
      const files = [
        new File([new Uint8Array([1, 2, 3])], 'photo.png', { type: 'image/png' }),
        new File(['hello'], 'notes.txt', { type: 'text/plain' }),
      ]
      Object.defineProperty(this, 'files', { configurable: true, value: files })
      this.dispatchEvent(new Event('change'))
    })
    try {
      const picked = await open({ multiple: true })
      expect(picked).toEqual([
        '/tmp/kivio-chat-paste/paste-photo.png',
        '/tmp/kivio-chat-paste/paste-doc.txt',
      ])
    } finally {
      clickSpy.mockRestore()
    }
  })
})
