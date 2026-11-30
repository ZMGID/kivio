import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import test from 'node:test'
import kivioMcpExtension from '../src-tauri/resources/pi/kivio-pi-mcp.mjs'

async function fixture(t) {
  const calls = []
  const cancelled = Promise.withResolvers()
  const started = Promise.withResolvers()
  const catalog = Object.entries({
    html_render: { html: { type: 'string' } },
    tool_search: { query: { type: 'string' } },
    tool_call: { name: { type: 'string' }, arguments: { type: 'object' } },
  }).map(([name, properties]) => ({
    name, description: name, inputSchema: { type: 'object', properties },
  }))
  const previewTool = { name: 'html_preview', inputSchema: { type: 'object' } }
  const state = { catalog, serverName: 'Kivio-server', revoked: false }
  const sessions = new Map()
  const server = createServer(async (request, response) => {
    const chunks = []
    for await (const chunk of request) chunks.push(chunk)
    const message = JSON.parse(Buffer.concat(chunks).toString())
    calls.push({ ...message, authorization: request.headers.authorization })
    const authorization = request.headers.authorization
    if (state.revoked || !['Bearer conversation-a', 'Bearer a', 'Bearer b'].includes(authorization)) {
      response.writeHead(401).end()
      return
    }
    assert.equal(request.headers['mcp-protocol-version'], '2025-11-25')
    let result
    if (message.method === 'initialize') {
      const sessionId = `session-${sessions.size + 1}`
      const dynamic = Object.hasOwn(message.params.capabilities.experimental ?? {}, 'kivio.dynamicToolList')
      sessions.set(sessionId, { authorization, dynamic, discovered: false })
      result = { protocolVersion: '2025-11-25', capabilities: { tools: { listChanged: dynamic } }, serverInfo: { name: state.serverName, version: '1' } }
      response.setHeader('mcp-session-id', sessionId)
    } else {
      const session = sessions.get(request.headers['mcp-session-id'])
      assert.equal(session?.authorization, authorization)
      if (message.method === 'notifications/cancelled') {
        cancelled.resolve(message.params.requestId)
      } else if (message.method === 'tools/list') {
        result = { tools: session.discovered ? [...state.catalog, previewTool] : state.catalog }
      } else if (message.method === 'tools/call') {
        const { name, arguments: args } = message.params
        if (name === 'tool_search') {
          result = { content: [{ type: 'text', text: 'Found HTML preview' }], structuredContent: args.names_only
            ? { names: [previewTool.name] }
            : { tools: [session.dynamic ? { name: previewTool.name } : previewTool] } }
          if (session.dynamic && !args.names_only && !session.discovered) {
            session.discovered = true
            const notice = { jsonrpc: '2.0', method: 'notifications/tools/list_changed' }
            const reply = { jsonrpc: '2.0', id: message.id, result }
            response.writeHead(200, { 'Content-Type': 'text/event-stream' })
            response.end(`event: message\ndata: ${JSON.stringify(notice)}\n\nevent: message\ndata: ${JSON.stringify(reply)}\n\n`)
            return
          }
        } else if (name === 'tool_call' && args.name === 'schedule') {
          result = { content: [{ type: 'text', text: 'Scheduled' }], structuredContent: { created: { id: 'schedule-1' } } }
        } else {
          if (args.html === 'wait') { started.resolve(message.id); return }
          if (args.html === 'error') result = { isError: true, content: [{ type: 'text', text: 'Invalid HTML' }] }
          else result = { content: [{ type: 'text', text: 'htmlrender-test.html' },
            { type: 'image', mimeType: 'image/png', data: 'cG5n' }], structuredContent: { height: 120 } }
        }
      }
    }
    if (message.id === undefined) { response.writeHead(202).end(); return }
    response.setHeader('Content-Type', 'application/json')
    response.end(JSON.stringify({ jsonrpc: '2.0', id: message.id, result }))
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  t.after(() => { server.closeAllConnections(); server.close() })
  const endpoint = `http://127.0.0.1:${server.address().port}/mcp`
  const load = async (authorization = 'Bearer conversation-a', dynamic = true) => {
    const tools = new Map()
    const events = new Map()
    let activeTools = ['read']
    const previous = { url: process.env.KIVIO_MCP_URL, authorization: process.env.KIVIO_MCP_AUTHORIZATION }
    process.env.KIVIO_MCP_URL = endpoint
    process.env.KIVIO_MCP_AUTHORIZATION = authorization
    try {
      await kivioMcpExtension({ registerTool: tool => tools.set(tool.name, tool), on: (event, handler) => events.set(event, handler),
        ...(dynamic ? { getActiveTools: () => activeTools, setActiveTools: tools => { activeTools = tools } } : {}) })
      assert.equal(process.env.KIVIO_MCP_AUTHORIZATION, authorization)
    } finally {
      for (const [key, value] of [['KIVIO_MCP_URL', previous.url], ['KIVIO_MCP_AUTHORIZATION', previous.authorization]]) {
        if (value === undefined) delete process.env[key]
        else process.env[key] = value
      }
    }
    return {
      tools, events, active: () => activeTools,
      execute: (html, signal) => tools.get('mcp__Kivio-server__html_render').execute('call', { html }, signal),
      search: args => tools.get('mcp__Kivio-server__tool_search').execute('search', args),
    }
  }
  return { state, calls, started: started.promise, cancelled: cancelled.promise, load }
}

test('Pi discovers chat tools and preserves text, images and structured output', async t => {
  const { load, calls } = await fixture(t)
  const client = await load()
  assert.deepEqual([...client.tools.keys()], [
    'mcp__Kivio-server__html_render', 'mcp__Kivio-server__tool_search', 'mcp__Kivio-server__tool_call',
  ])
  const result = await client.execute('<p>Hello</p>')
  assert.deepEqual(result.content, [{ type: 'text', text: 'htmlrender-test.html' }, { type: 'image', mimeType: 'image/png', data: 'cG5n' }])
  assert.deepEqual(result.structuredContent, { height: 120 })
  assert.ok(calls.every(call => call.authorization === 'Bearer conversation-a'))
  assert.deepEqual(calls.at(-1).params, { name: 'html_render', arguments: { html: '<p>Hello</p>' } })
  await assert.rejects(client.execute('error'), /Invalid HTML/)
})

test('Pi keeps credentials separate and cannot call after revocation', async t => {
  const { load, calls, state } = await fixture(t)
  await assert.rejects(load('Bearer wrong'), /failed \(401\)/)
  const a = await load('Bearer a')
  const b = await load('Bearer b')
  await a.execute('a')
  await b.execute('b')
  assert.deepEqual(calls.filter(call => call.method === 'tools/call').map(call => call.authorization), ['Bearer a', 'Bearer b'])
  state.revoked = true
  await assert.rejects(a.execute('late'), /failed \(401\)/)
})

test('Pi forwards scheduling through the registered conversation tool without extension UI', async t => {
  const { calls, load } = await fixture(t)
  const client = await load()
  const args = { name: 'schedule', arguments: { action: 'create', name: 'Daily news',
    prompt: 'Summarize the news', schedule: { kind: 'daily', time: '09:00' } } }
  const result = await client.tools.get('mcp__Kivio-server__tool_call').execute('schedule-call', args)
  assert.deepEqual(calls.at(-1).params, { name: 'tool_call', arguments: args })
  assert.equal(calls.at(-1).authorization, 'Bearer conversation-a')
  assert.equal(result.structuredContent.created.id, 'schedule-1')
})

test('Pi cancellation notifies MCP and shutdown prevents further requests', async t => {
  const { load, started, cancelled, calls } = await fixture(t)
  const client = await load()
  const controller = new AbortController()
  const pending = client.execute('wait', controller.signal)
  const rejected = assert.rejects(pending, /abort/i)
  const id = await started
  controller.abort()
  await rejected
  assert.equal(await cancelled, id)
  client.events.get('session_shutdown')()
  const count = calls.length
  await assert.rejects(client.execute('late'), /abort/i)
  assert.equal(calls.length, count)
})

test('Pi validates the Kivio server and its authorized tool definitions', async t => {
  const { load, state } = await fixture(t)
  state.serverName = 'Other server'
  await assert.rejects(load(), /Invalid Kivio-server initialization/)
  state.serverName = 'Kivio-server'
  state.catalog[0].name = 'kivio_send_message'
  const client = await load()
  assert.ok(client.tools.has('mcp__Kivio-server__kivio_send_message'))
  state.catalog[0].inputSchema = { type: 'array' }
  await assert.rejects(load(), /Invalid Kivio-server chat tool/)
})

test('Pi refreshes and activates dynamically discovered tools after the list-changed notification', async t => {
  const { load, calls } = await fixture(t)
  const client = await load()
  const name = 'mcp__Kivio-server__html_preview'
  assert.ok(!client.tools.has(name))
  const lists = () => calls.filter(call => call.method === 'tools/list').length
  assert.deepEqual((await client.search({ query: 'html', names_only: true })).structuredContent, { names: ['html_preview'] })
  assert.equal(lists(), 1)
  assert.ok(!client.tools.has(name))
  await client.search({ query: 'html' })
  assert.equal(lists(), 2)
  assert.deepEqual(client.active(), ['read', name])
  assert.equal((await client.tools.get(name).execute('preview', {})).structuredContent.height, 120)
  await client.search({ query: 'html' })
  assert.equal(lists(), 2)
})

test('Pi without activation support uses the fixed catalog and receives full search definitions', async t => {
  const { load } = await fixture(t)
  const client = await load('Bearer conversation-a', false)
  const result = await client.search({ query: 'html' })
  assert.deepEqual(result.structuredContent.tools, [{ name: 'html_preview', inputSchema: { type: 'object' } }])
  assert.ok(!client.tools.has('mcp__Kivio-server__html_preview'))
})
