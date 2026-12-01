const PROTOCOL = '2025-11-25'

export default async function kivioMcpExtension(pi) {
  const endpoint = process.env.KIVIO_MCP_URL
  const authorization = process.env.KIVIO_MCP_AUTHORIZATION
  if (!endpoint || !authorization) throw new Error('Kivio-server connection is missing')
  const url = new URL(endpoint)
  if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || url.pathname !== '/mcp') {
    throw new Error('Kivio-server must use the local MCP endpoint')
  }
  let nextId = 1
  let sessionId
  const dynamicTools = typeof pi.getActiveTools === 'function' && typeof pi.setActiveTools === 'function'
  const shutdown = new AbortController()
  const post = async (message, signal) => {
    const response = await fetch(url, {
      method: 'POST', redirect: 'error', signal,
      headers: {
        Authorization: authorization, 'Content-Type': 'application/json',
        Accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': PROTOCOL,
        ...(sessionId ? { 'MCP-Session-Id': sessionId } : {}),
      },
      body: JSON.stringify({ jsonrpc: '2.0', ...message }),
    })
    sessionId = response.headers.get('mcp-session-id') || sessionId
    if (!response.ok) throw new Error(`Kivio-server ${message.method} failed (${response.status})`)
    if (message.id === undefined) { await response.body?.cancel(); return }
    let reply
    if (response.headers.get('content-type')?.startsWith('text/event-stream')) {
      // The loopback server finishes this POST after its notification and JSON-RPC reply.
      const events = (await response.text()).split(/\r?\n\r?\n/).filter(Boolean).map(event =>
        JSON.parse(event.split(/\r?\n/).filter(line => line.startsWith('data:')).map(line => line.slice(5)).join('\n')))
      reply = events.find(event => event.id === message.id)
      if (dynamicTools && events.some(event => event.method === 'notifications/tools/list_changed')) {
        await loadTools(signal, true)
      }
    } else {
      reply = await response.json()
    }
    if (reply?.id !== message.id || reply.jsonrpc !== '2.0') throw new Error('Invalid Kivio-server response')
    if (reply.error) throw new Error(reply.error.message || 'Kivio-server request failed')
    return reply.result
  }
  const request = async (method, params, signal) => {
    const id = nextId++
    try {
      return await post({ id, method, params }, signal)
    } catch (error) {
      if (signal.aborted && !shutdown.signal.aborted) {
        await post({ method: 'notifications/cancelled', params: { requestId: id } }, AbortSignal.timeout(1000)).catch(() => {})
      }
      throw error
    }
  }
  pi.on('session_shutdown', () => shutdown.abort())
  const startupSignal = AbortSignal.any([shutdown.signal, AbortSignal.timeout(10_000)])
  const initialized = await request('initialize', {
    protocolVersion: PROTOCOL, capabilities: dynamicTools ? { experimental: { 'kivio.dynamicToolList': {} } } : {},
    clientInfo: { name: 'kivio-pi', version: '1.0.0' },
  }, startupSignal)
  if (initialized?.serverInfo?.name !== 'Kivio-server' || initialized.protocolVersion !== PROTOCOL) {
    throw new Error('Invalid Kivio-server initialization')
  }
  await post({ method: 'notifications/initialized' }, startupSignal)
  const registered = new Set()
  async function loadTools(signal, activate = false) {
    const added = []
    const catalog = await request('tools/list', {}, signal)
    if (!Array.isArray(catalog?.tools)) throw new Error('Invalid Kivio-server tool catalog')
    for (const tool of catalog.tools) {
      if (typeof tool?.name !== 'string' || !/^[a-zA-Z0-9_-]+$/.test(tool.name) || !tool.inputSchema || tool.inputSchema.type !== 'object') {
        throw new Error('Invalid Kivio-server chat tool')
      }
      if (registered.has(tool.name)) continue
      pi.registerTool({
        name: `mcp__Kivio-server__${tool.name}`, label: tool.name,
        description: tool.description || tool.name, parameters: tool.inputSchema,
        async execute(_id, args, signal) {
          const result = await request('tools/call', { name: tool.name, arguments: args },
            AbortSignal.any([shutdown.signal, ...(signal ? [signal] : []), AbortSignal.timeout(630_000)]))
          if (dynamicTools && initialized.capabilities?.tools?.listChanged && tool.name === 'tool_search'
            && Array.isArray(result?.structuredContent?.tools)
            && result.structuredContent.tools.some(found => !registered.has(found?.name))) {
            await loadTools(AbortSignal.any([shutdown.signal, AbortSignal.timeout(10_000)]), true)
          }
          if (!Array.isArray(result?.content)) throw new Error('Invalid Kivio-server tool result')
          const content = result.content.filter(part => part?.type === 'text' && typeof part.text === 'string'
            || part?.type === 'image' && typeof part.data === 'string' && typeof part.mimeType === 'string')
          if (result.isError) throw new Error(content.filter(part => part.type === 'text').map(part => part.text).join('\n') || 'Kivio-server tool failed')
          return { content, structuredContent: result.structuredContent, details: { server: 'Kivio-server', tool: tool.name } }
        },
      })
      registered.add(tool.name)
      added.push(`mcp__Kivio-server__${tool.name}`)
    }
    if (activate && added.length) {
      const active = pi.getActiveTools()
      const missing = added.filter(name => !active.includes(name))
      if (missing.length) pi.setActiveTools([...active, ...missing])
    }
  }
  await loadTools(startupSignal)
}
