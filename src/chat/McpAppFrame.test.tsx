import { act, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../api/tauri'
import { McpAppFrame, type McpAppReference } from './McpAppFrame'

vi.mock('../api/tauri', () => ({
  api: {
    loadMcpAppResource: vi.fn(),
    callMcpAppTool: vi.fn(),
    releaseHtmlPreview: vi.fn(async () => {}),
    openExternal: vi.fn(async () => {}),
  },
}))

const reference: McpAppReference = {
  serverId: 'srv-weather',
  toolName: 'get_forecast',
  resourceUri: 'ui://weather/dashboard',
  title: 'Weather Dashboard',
  toolResult: {
    content: [{ type: 'text', text: 'Sunny 22C' }],
    structuredContent: { city: 'Beijing', tempC: 22 },
    isError: false,
  },
}

const origin = {
  conversationId: 'conv_weather',
  serverId: reference.serverId,
  resourceUri: reference.resourceUri,
  originToolCallId: 'call-1',
}

const frameIdentity = {
  conversationId: origin.conversationId,
  originToolCallId: origin.originToolCallId,
}

const dispatchFrom = (source: MessageEventSource | null, data: unknown) => {
  act(() => {
    window.dispatchEvent(new MessageEvent('message', { source, data }))
  })
}

describe('McpAppFrame (SEP-1865 Host)', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.mocked(api.loadMcpAppResource).mockResolvedValue({
      previewId: 'app-preview-1',
      url: 'kivio-preview://localhost/app-preview-1',
      mimeType: 'text/html;profile=mcp-app',
      prefersBorder: true,
    })
    HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', '') }
    HTMLDialogElement.prototype.close = function () { this.removeAttribute('open'); this.dispatchEvent(new Event('close')) }
  })

  afterEach(() => {
    delete (navigator as { userActivation?: unknown }).userActivation
  })

  it('completes ui/initialize handshake, pushes tool-input and tool-result, and releases preview on unmount', async () => {
    const { unmount } = render(
      <McpAppFrame
        reference={reference}
        {...frameIdentity}
        toolCallId="call-1"
        toolArguments={JSON.stringify({ city: 'Beijing' })}
      />,
    )
    await act(async () => { await Promise.resolve() })

    expect(api.loadMcpAppResource).toHaveBeenCalledWith(origin)
    const iframe = screen.getByTitle('Weather Dashboard') as HTMLIFrameElement
    expect(iframe).toHaveAttribute('sandbox', 'allow-scripts')
    expect(iframe.getAttribute('sandbox')).not.toContain('allow-same-origin')
    expect(iframe.getAttribute('src')).toMatch(/^kivio-preview:\/\/localhost\/app-preview-1#kivio-theme=/)

    const post = vi.spyOn(iframe.contentWindow!, 'postMessage')
    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 1,
      method: 'ui/initialize',
      params: { protocolVersion: '2026-01-26', appInfo: { name: 'Weather', version: '1.0.0' } },
    })
    expect(post).toHaveBeenCalledWith(expect.objectContaining({
      jsonrpc: '2.0',
      id: 1,
      result: expect.objectContaining({
        protocolVersion: '2026-01-26',
        hostInfo: expect.objectContaining({ name: 'Kivio' }),
        hostCapabilities: expect.objectContaining({ serverTools: {}, message: {}, openLinks: {} }),
        hostContext: expect.objectContaining({
          displayMode: 'inline',
          styles: expect.objectContaining({
            variables: expect.objectContaining({ '--background': expect.any(String), '--chart-1': expect.any(String) }),
          }),
        }),
      }),
    }), '*')
    // 未实现 updateModelContext 就不能在能力里宣告它，否则 app 会以为上下文会被采纳。
    const initReply = post.mock.calls[0][0] as { result: { hostCapabilities: Record<string, unknown> } }
    expect(initReply.result.hostCapabilities).not.toHaveProperty('updateModelContext')
    // 调用该方法的 -32601 回执由下面 "rejects ui/update-model-context" 用例覆盖。

    post.mockClear()
    dispatchFrom(iframe.contentWindow, { jsonrpc: '2.0', method: 'ui/notifications/initialized', params: {} })
    expect(post).toHaveBeenCalledWith({
      jsonrpc: '2.0',
      method: 'ui/notifications/tool-input',
      params: { arguments: { city: 'Beijing' } },
    }, '*')
    expect(post).toHaveBeenCalledWith({
      jsonrpc: '2.0',
      method: 'ui/notifications/tool-result',
      params: reference.toolResult,
    }, '*')

    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      method: 'ui/notifications/size-changed',
      params: { height: 540 },
    })
    expect(iframe.style.height).toBe('540px')
    // Once the app manages its own size via SEP-1865, fallback bootstrap height pings must not override it.
    dispatchFrom(iframe.contentWindow, { kivioHtmlPreview: 'height', value: 520 })
    expect(iframe.style.height).toBe('540px')

    unmount()
    expect(api.releaseHtmlPreview).toHaveBeenCalledWith('app-preview-1')
  })

  it('proxies tools/call strictly to the owning server and gates ui/message & ui/open-link by user activation', async () => {
    const onSendPrompt = vi.fn()
    vi.mocked(api.callMcpAppTool).mockResolvedValue({
      content: [{ type: 'text', text: 'Refreshed' }],
      structuredContent: { tempC: 24 },
      isError: false,
    })

    render(<McpAppFrame reference={reference} {...frameIdentity} onSendPrompt={onSendPrompt} />)
    await act(async () => { await Promise.resolve() })
    const iframe = screen.getByTitle('Weather Dashboard') as HTMLIFrameElement
    const post = vi.spyOn(iframe.contentWindow!, 'postMessage')

    // tools/call proxy
    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'call-refresh',
      method: 'tools/call',
      params: { name: 'refresh_forecast', arguments: { unit: 'C' } },
    })
    await act(async () => { await Promise.resolve() })
    expect(api.callMcpAppTool).toHaveBeenCalledWith({
      origin, toolName: 'refresh_forecast', arguments: { unit: 'C' },
    })
    expect(post).toHaveBeenCalledWith({
      jsonrpc: '2.0',
      id: 'call-refresh',
      result: {
        content: [{ type: 'text', text: 'Refreshed' }],
        structuredContent: { tempC: 24 },
        isError: false,
      },
    }, '*')

    // ui/message rejected without user activation
    post.mockClear()
    Object.defineProperty(navigator, 'userActivation', { configurable: true, value: { isActive: false } })
    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'msg-1',
      method: 'ui/message',
      params: { role: 'user', content: [{ type: 'text', text: 'Show 7-day forecast' }] },
    })
    expect(onSendPrompt).not.toHaveBeenCalled()
    expect(post).toHaveBeenCalledWith({ jsonrpc: '2.0', id: 'msg-1', result: { isError: true } }, '*')

    // ui/message accepted with user activation
    post.mockClear()
    Object.defineProperty(navigator, 'userActivation', { configurable: true, value: { isActive: true } })
    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'msg-2',
      method: 'ui/message',
      params: { role: 'user', content: [{ type: 'text', text: 'Show 7-day forecast' }] },
    })
    expect(onSendPrompt).toHaveBeenCalledWith('Show 7-day forecast')
    expect(post).toHaveBeenCalledWith({ jsonrpc: '2.0', id: 'msg-2', result: { isError: false } }, '*')

    // ui/open-link allows https with activation and rejects javascript:
    post.mockClear()
    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'link-bad',
      method: 'ui/open-link',
      params: { url: 'javascript:alert(1)' },
    })
    expect(api.openExternal).not.toHaveBeenCalled()
    expect(post).toHaveBeenCalledWith({ jsonrpc: '2.0', id: 'link-bad', result: { isError: true } }, '*')

    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'link-ok',
      method: 'ui/open-link',
      params: { url: 'https://example.com/weather' },
    })
    await act(async () => { await Promise.resolve() })
    expect(api.openExternal).toHaveBeenCalledWith('https://example.com/weather')
  })

  it('rejects ui/update-model-context with method-not-found instead of faking success', async () => {
    render(<McpAppFrame reference={reference} {...frameIdentity} />)
    await act(async () => { await Promise.resolve() })
    const iframe = screen.getByTitle('Weather Dashboard') as HTMLIFrameElement
    const post = vi.spyOn(iframe.contentWindow!, 'postMessage')

    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'ctx-1',
      method: 'ui/update-model-context',
      params: { context: { city: 'Beijing' } },
    })
    expect(post).toHaveBeenCalledWith({
      jsonrpc: '2.0',
      id: 'ctx-1',
      error: { code: -32601, message: 'Method not found: ui/update-model-context' },
    }, '*')
    expect(post).not.toHaveBeenCalledWith(expect.objectContaining({ id: 'ctx-1', result: {} }), '*')
  })

  it('switches display mode on ui/request-display-mode and falls back cleanly on load error', async () => {
    const { rerender } = render(<McpAppFrame reference={reference} {...frameIdentity} fallback={<div>Tool fallback</div>} />)
    await act(async () => { await Promise.resolve() })
    const iframe = screen.getByTitle('Weather Dashboard') as HTMLIFrameElement
    const post = vi.spyOn(iframe.contentWindow!, 'postMessage')

    dispatchFrom(iframe.contentWindow, {
      jsonrpc: '2.0',
      id: 'mode-1',
      method: 'ui/request-display-mode',
      params: { mode: 'fullscreen' },
    })
    expect(post).toHaveBeenCalledWith({ jsonrpc: '2.0', id: 'mode-1', result: { mode: 'fullscreen' } }, '*')
    expect(screen.getAllByTitle('Weather Dashboard')).toHaveLength(2)
    // inline 实例始终收到 inline 的 host context，不会被误报成 fullscreen（全屏由 dialog 实例承担）。
    const contexts = post.mock.calls
      .map(([message]) => message as { method?: string; params?: { displayMode?: string } })
      .filter((message) => message.method === 'ui/notifications/host-context-changed')
    expect(contexts.length).toBeGreaterThan(0)
    expect(contexts.every((message) => message.params?.displayMode === 'inline')).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: '关闭' }))

    vi.mocked(api.loadMcpAppResource).mockRejectedValueOnce(new Error('offline'))
    rerender(<McpAppFrame reference={{ ...reference, resourceUri: 'ui://weather/broken' }} {...frameIdentity} fallback={<div>Tool fallback</div>} />)
    await act(async () => { await Promise.resolve(); await Promise.resolve() })
    expect(screen.getByText('Tool fallback')).toBeVisible()
  })
})
