import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { mkdir, mkdtemp, realpath, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { isAbsolute, join } from 'node:path'
import vm from 'node:vm'
import test from 'node:test'

const source = readFileSync(new URL('../src-tauri/resources/dsh/kivio-dsh-bridge.mjs', import.meta.url), 'utf8')

function fixture(preset = 'standard', previous = { provider: 'deepseek-official', model: 'flash', reasoningEffort: 'low' }) {
  const scope = {
    HarnessSdkJsonRpcServer: class {
      async prompt(params) {
        const record = await this.getOrCreateSession(params.sessionId)
        record.handle.agent.followup({ content: params.contentBlocks })
        return { messageId: 'prompt-1' }
      }
    },
    Buffer,
    realpath,
    isAbsolute,
    McpClient: { Config: value => value },
    carrierKeyOf: carrier => carrier?.parent,
    createUserMessage: message => ({ ...message, id: 'message-1' }),
    process: { platform: process.platform, env: { DSH_AGENT_PRESET: preset, DSH_PERMISSION_MODE: 'read-only' } },
    console,
  }
  vm.runInNewContext(source.slice(0, source.indexOf('export const name'))
    .replace(/^import .*$/gm, '').replace('export class ', 'class ')
    + '\nglobalThis.Bridge = KivioHarnessSdkJsonRpcServer', scope)
  const server = Object.create(scope.Bridge.prototype)
  const mounted = []
  const injected = []
  let selection = previous
  const agent = {
    id: 'session-1',
    session: { id: 'session-1', header: { cwd: 'D:/project', agentPreset: preset }, permissionPreset: 'danger-full-access' },
    model: { current: () => selection, select: value => { selection = value } },
    steer: message => injected.push(message),
    followup: () => { throw new Error('steering must not enqueue a follow-up') },
  }
  const services = {
    agentPresets: { mount: async (_ctx, id) => mounted.push(id), presetForSession: session => session.selectedPreset ?? session.header.agentPreset },
    permissionPresets: { set: (session, mode) => { session.permissionPreset = mode } },
  }
  Object.assign(server, {
    provider: 'deepseek-official', model: 'flash', sessions: new Map(),
    sessionCreations: new Map(),
    lifetime: new AbortController(),
    assertLiveAgent: () => {},
    attachToWorkspace: async () => {},
    ctx: {
      agents: { get: () => agent, resume: async options => {
        await options.setup({ agent }, agent)
        return { agent }
      } },
      get: name => services[name],
    },
  })
  return { server, agent, mounted, injected, services }
}

test('cold import lists and reads original top-level sessions without opening an agent', async t => {
  const root = await mkdtemp(join(tmpdir(), 'kivio-dsh-import-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const project = join(root, 'project')
  const other = join(root, 'project2')
  await Promise.all([mkdir(project), mkdir(other)])
  const { server, agent, services } = fixture()
  const input = [{ type: 'text', text: 'The original prompt' }, { type: 'image', attachment: { id: 'ref' } }]
  const events = [
    { type: 'user/message', time: 100, data: { source: { kind: 'user' }, content: input } },
    { type: 'user/message', time: 150, data: { source: { kind: 'runtime-context' }, content: [{ type: 'text', text: 'hidden' }] } },
    { type: 'assistant/message', time: 200, data: { message: { content: [{ type: 'text', text: 'The original reply' }] } } },
    { type: 'session/title', time: 210, data: { title: 'Native title' } },
  ]
  const store = new Map([
    ['native-terminal-id', { header: { id: 'native-terminal-id', cwd: project }, events }],
    ['sibling', { header: { id: 'sibling', cwd: other }, events }],
    ['child', { header: { id: 'child', cwd: project, origin: 'subagent' }, events }],
    ['moved', { header: { id: 'moved', cwd: project }, events: [...events, { type: 'workspace-root/change', data: { cwd: other } }] }],
    ['empty', { header: { id: 'empty', cwd: project }, events: [] }],
  ])
  const opened = new Set()
  server.ctx.agents = { resume: () => assert.fail('import must not activate a native session') }
  server.ctx.attachments = { readImage: async ({ id }) => {
    assert.equal(id, 'ref')
    return { ref: { mediaType: 'image/png' }, data: Buffer.from('picture') }
  } }
  server.ctx.sessionPersistence = {
    list: async () => [...store.values()],
    open: async (id, access) => {
      assert.equal(access, 'read')
      opened.add(id)
      return { ...store.get(id), read: async () => store.get(id), close: async () => opened.delete(id) }
    },
  }

  const listed = await server.handleRequest('kivio/session.list', { cwd: project })
  assert.deepEqual(JSON.parse(JSON.stringify(listed)), { sessions: [
    { sessionId: 'native-terminal-id', cwd: project, title: 'Native title', updatedAt: 200, messageCount: 2 },
  ] })
  const history = await server.handleRequest('kivio/session.history', { cwd: project, sessionId: 'native-terminal-id' })
  assert.deepEqual(JSON.parse(JSON.stringify(history)), { events: [
    { type: 'user/message', time: 100, data: { content: [input[0], { type: 'image', mediaType: 'image/png', data: 'cGljdHVyZQ==' }] } },
    { type: 'assistant/message', time: 200, data: { content: [{ type: 'text', text: 'The original reply' }] } },
  ] })
  for (const id of ['sibling', 'child', 'moved']) {
    await assert.rejects(server.handleRequest('kivio/session.history', { cwd: project, sessionId: id }), /different project|subagent/)
  }
  await assert.rejects(server.handleRequest('session/open', {
    sessionId: 'moved', resume: true, expectedCwd: project,
  }), /does not match the imported project/)
  agent.session.header.cwd = project
  services.workingDirectory = { get: () => other }
  server.ctx.agents.resume = async options => {
    await options.setup({ agent }, agent)
    return { agent }
  }
  await assert.rejects(server.handleRequest('session/open', {
    sessionId: 'native-terminal-id', resume: true, expectedCwd: project,
  }), /does not match the imported project/)
  assert.equal(opened.size, 0)
  assert.equal(server.sessions.size, 0)
})

test('custom presets reach the registry; old code sessions mount ptc', async () => {
  for (const [saved, expected] of [['my-reviewer', 'my-reviewer'], ['code', 'ptc']]) {
    const { server, mounted } = fixture(saved)
    assert.equal(server.agentPreset(), expected)
    await server.resumeSession('session-1')
    assert.deepEqual(mounted, [expected])
  }
  assert.throws(() => fixture('../outside').server.agentPreset(), /invalid/)
})

test('resume updates the durable model and explicit effort', async () => {
  const { server, agent } = fixture()
  server.model = 'pro'
  server.reasoningEffort = 'max'
  await server.resumeSession('session-1')
  assert.equal(agent.model.current().model, 'pro')
  assert.equal(agent.model.current().reasoningEffort, 'max')
})

test('auto effort survives same-route resume but does not leak into another model', async () => {
  for (const [model, effort] of [['flash', 'low'], ['pro', undefined]]) {
    const { server, agent } = fixture()
    server.model = model
    await server.resumeSession('session-1')
    assert.equal(agent.model.current().reasoningEffort, effort)
  }
})

test('steer uses the native inbox without replacing followup', async () => {
  const { server, agent, injected } = fixture()
  await server.resumeSession('session-1')
  const followup = agent.followup
  const result = await server.steer({ sessionId: 'session-1', contentBlocks: [{ type: 'text', text: 'change direction' }] })
  assert.equal(result.messageId, 'message-1')
  assert.equal(injected[0].content[0].text, 'change direction')
  assert.equal(agent.followup, followup)
})

test('resume follows the native preset projection after a selection changes', async () => {
  const { server, agent, mounted } = fixture('standard')
  agent.session.selectedPreset = 'minimal'
  await server.resumeSession('session-1')
  assert.deepEqual(mounted, ['minimal'])
})

test('resume replaces stored full access with the current read-only selection', async () => {
  const { server, agent } = fixture()
  await server.resumeSession('session-1')
  assert.equal(agent.session.permissionPreset, 'read-only')
})

test('fresh and resumed agents mount their conversation MCP client after the preset', async () => {
  for (const resume of [false, true]) {
    const { server, services } = fixture()
    const config = { transport: 'streamable-http', serverName: 'Kivio-server', url: 'http://127.0.0.1:1234/mcp',
      headers: { Authorization: 'Bearer conversation-only' }, toolCallTimeoutMs: 630_000 }
    server.kivioMcp = config
    server.kivioMcpTools = ['tool_search', 'tool_call', 'unavailable']
    const calls = []
    services.agentPresets.mount = async () => calls.push('preset')
    const definitions = new Map()
    services.tools = { get: name => definitions.get(name) }
    let approve
    const agentCtx = { plugin: async (plugin, options) => {
      assert.equal(plugin.Config(config), options)
      calls.push(options)
      for (const name of ['mcp__Kivio-server__tool_search', 'mcp__Kivio-server__tool_call', 'mcp__third-party__tool_call']) {
        definitions.set(name, { name })
      }
    }, on: (event, handler, options) => {
      assert.equal(event, 'approval/request')
      assert.equal(options.prepend, true)
      approve = handler
    } }
    const agent = { id: 'session-1', session: { header: {} }, model: { current: () => ({}), select: () => {} } }
    const create = async options => { await options.setup(agentCtx, agent); return { agent } }
    server.ctx.agents = { create, resume: create }
    if (resume) await server.resumeSession(agent.id)
    else await server.createFreshSession(agent.id)
    assert.equal(calls[0], 'preset')
    assert.equal(calls[1], config)
    assert.equal(calls.length, 2)
    assert.equal(agent.session.permissionPreset, 'read-only')
    const decide = (toolName, owner = agent) => approve({ agent: owner, toolName }, () => 'ask')
    for (const name of server.kivioMcpTools.slice(0, 2)) {
      assert.equal(await decide(`mcp__Kivio-server__${name}`), 'allowed-once')
    }
    for (const name of ['mcp__third-party__tool_call', 'tool_call', 'bash', 'mcp__Kivio-server__unavailable']) {
      assert.equal(await decide(name), 'ask')
    }
    assert.equal(await decide('mcp__Kivio-server__tool_call', { id: 'another-agent' }), 'ask')
    definitions.set('mcp__Kivio-server__tool_call', { name: 'mcp__Kivio-server__tool_call' })
    assert.equal(await decide('mcp__Kivio-server__tool_call'), 'ask')
  }
})

test('stop job passes the owning session id to the native registry', async () => {
  const { server, agent } = fixture()
  await server.resumeSession('session-1')
  let stopped = false
  server.ctx.jobs = { list: caller => {
    assert.equal(caller, agent.id)
    return [{ id: 'bash-1' }]
  }, kill: (id, caller) => {
    assert.equal(id, 'bash-1')
    assert.equal(caller, agent.id)
    stopped = true
    return 'requested'
  } }
  assert.equal((await server.stopJob({ sessionId: agent.id, jobId: 'bash-1' })).outcome, 'requested')
  assert.equal(stopped, true)
})

test('a refused child interruption cannot fall through to direct cancellation', async () => {
  const { server, agent } = fixture()
  await server.resumeSession('session-1')
  let cancelled = false
  server.ctx.subagents = { interrupt: () => { throw new Error('belongs to another parent session') } }
  server.ctx.agents.get = () => ({ cancel: () => { cancelled = true } })
  await assert.rejects(server.stopJob({ sessionId: agent.id, jobId: 'foreign-child' }), /another parent/)
  assert.equal(cancelled, false)
})

test('an image upload cannot be overtaken by a later prompt or steer', async () => {
  for (const firstMethod of ['prompt', 'steer']) {
    const { server, agent, services } = fixture()
    await server.resumeSession('session-1')
    const started = Promise.withResolvers()
    const uploaded = Promise.withResolvers()
    const delivered = []
    agent.followup = message => delivered.push(message.content[0].text)
    agent.steer = agent.followup
    services.attachments = { saveImage: async () => {
      started.resolve()
      await uploaded.promise
      return { attachmentId: 'image-1', mediaType: 'image/png' }
    } }
    const first = server[firstMethod]({ sessionId: agent.id, contentBlocks: [
      { type: 'text', text: 'first' }, { type: 'image', mediaType: 'image/png', data: 'aGVsbG8=' },
    ] })
    await started.promise
    const second = server.prompt({ sessionId: agent.id, contentBlocks: [{ type: 'text', text: 'second' }] })
    const third = server.steer({ sessionId: agent.id, contentBlocks: [{ type: 'text', text: 'third' }] })
    await new Promise(resolve => setImmediate(resolve))
    uploaded.resolve()
    await Promise.all([first, second, third])
    assert.deepEqual(delivered, ['first', 'second', 'third'])
  }
})

test('an image upload failure does not stall later input', async () => {
  const { server, agent, services } = fixture()
  await server.resumeSession('session-1')
  services.attachments = { saveImage: async () => { throw new Error('disk full') } }
  const delivered = []
  agent.followup = message => delivered.push(message.content[0].text)
  const failed = assert.rejects(server.prompt({ sessionId: agent.id, contentBlocks: [
    { type: 'image', mediaType: 'image/png', data: 'aGVsbG8=' },
  ] }), /disk full/)
  await server.prompt({ sessionId: agent.id, contentBlocks: [{ type: 'text', text: 'next' }] })
  await failed
  assert.deepEqual(delivered, ['next'])
})

test('shutdown during image upload prevents steering a disposed session', async () => {
  const { server, agent, services, injected } = fixture()
  await server.resumeSession('session-1')
  const started = Promise.withResolvers()
  const uploaded = Promise.withResolvers()
  services.attachments = { saveImage: async () => {
    started.resolve()
    await uploaded.promise
    return { attachmentId: 'image-1', mediaType: 'image/png' }
  } }
  const rejected = assert.rejects(server.steer({ sessionId: agent.id, contentBlocks: [
    { type: 'image', mediaType: 'image/png', data: 'aGVsbG8=' },
  ] }), /shutdown/)
  await started.promise
  server.lifetime.abort(new Error('shutdown'))
  uploaded.resolve()
  await rejected
  assert.equal(injected.length, 0)
})

test('native job cancellation failures are reported without trying another target', async () => {
  const { server, agent } = fixture()
  await server.resumeSession('session-1')
  server.ctx.jobs = { list: () => [{ id: 'bash-1' }], kill: () => { throw new Error('kill failed') } }
  let interrupted = false
  server.ctx.subagents = { interrupt: () => { interrupted = true } }
  await assert.rejects(server.stopJob({ sessionId: agent.id, jobId: 'bash-1' }), /kill failed/)
  assert.equal(interrupted, false)
})


test('subagent lifecycle preserves exact parent, child and run identity', () => {
  const { server } = fixture()
  const listeners = new Map(), sent = []
  server.ctx.on = (name, listener) => { listeners.set(name, listener); return () => listeners.delete(name) }
  server.transport = { notify: (method, params) => sent.push({ method, ...params }) }
  const dispose = server.subscribeSubagentLifecycle()
  const carrier = { parent: { session: { id: 'parent-a' } } }
  listeners.get('subagent/start').call(carrier, { id: 'child-b', runId: 'run-2', provider: 'local', local: true })
  listeners.get('subagent/end').call(carrier, { id: 'child-b', runId: 'run-1', stopReason: 'cancelled' })
  listeners.get('subagent/start').call({}, { id: 'foreign', runId: 'other' })
  assert.equal(sent.length, 2)
  assert.equal(sent[0].parentSessionId, 'parent-a')
  assert.equal(sent[0].childSessionId, 'child-b')
  assert.equal(sent[0].runId, 'run-2')
  assert.equal(sent[1].runId, 'run-1')
  assert.equal(sent[1].stopReason, 'cancelled')
  assert.equal(sent[0].method, 'kivio/subagent.started')
  dispose()
  assert.equal(listeners.size, 0)
})

test('assistant chunks reach JSON-RPC before the durable message commits', () => {
  const { server, agent } = fixture()
  const listeners = new Map(), sent = []
  server.ctx.on = (name, listener) => { listeners.set(name, listener); return () => listeners.delete(name) }
  server.transport = { notify: (method, params) => sent.push(JSON.parse(JSON.stringify({ method, params }))) }
  const dispose = server.subscribeAssistantStream()
  const stream = listeners.get('agent/assistant-stream')
  stream({ agent, frame: { type: 'start', attemptId: 'a', revision: 1, turn: 1, step: 1 } })
  assert.equal(sent[0].params.event.type, 'kivio/assistant-start')

  const chunk = { type: 'text-delta', text: '你' }
  stream({ agent, frame: { type: 'chunk', attemptId: 'a', revision: 2, index: 0, time: 10, chunk } })
  assert.deepEqual(sent.slice(1), [{ method: 'session.event', params: {
    sessionId: agent.id,
    event: { type: 'assistant/chunk', time: 10,
      data: { type: 'chunk', attemptId: 'a', revision: 2, index: 0, time: 10, chunk } },
  } }])
  stream({ agent, frame: { type: 'chunk', attemptId: 'a', revision: 3, index: 1, time: 11,
    chunk: { type: 'reasoning-delta', text: '想' } } })
  stream({ agent, frame: { type: 'chunk', attemptId: 'a', revision: 4, index: 2, time: 12,
    chunk: { type: 'text-delta', text: '好' } } })
  stream({ agent: { session: { id: 'child-1' } }, frame: { type: 'chunk', time: 13,
    chunk: { type: 'text-delta', text: 'child' } } })
  stream({ agent, frame: { type: 'end', attemptId: 'a', revision: 5, index: 3,
    outcome: { kind: 'committed', eventType: 'assistant/message', seq: 7 } } })
  assert.deepEqual(sent.filter(({ params }) => params.event.type === 'assistant/chunk')
    .map(({ params }) => [params.sessionId, params.event.data.chunk.text]), [
    ['session-1', '你'], ['session-1', '想'], ['session-1', '好'], ['child-1', 'child'],
  ])
  dispose()
  assert.equal(listeners.size, 0)
})

test('stream revisions are isolated per agent and duplicate frames are ignored', () => {
  const { server, agent } = fixture()
  let stream
  const sent = []
  server.ctx.on = (_name, listener) => { stream = listener; return () => {} }
  server.transport = { notify: (_method, params) => sent.push(params) }
  server.subscribeAssistantStream()
  const frame = { type: 'chunk', attemptId: 'a', revision: 3, chunk: { type: 'text-delta', text: 'one' } }
  stream({ agent, frame })
  stream({ agent, frame })
  stream({ agent, frame: { ...frame, revision: 2 } })
  stream({ agent: { session: { id: 'child' } }, frame })
  stream({ agent: { session: agent.session }, frame: { ...frame, revision: 1 } })
  assert.deepEqual(sent.map(event => event.sessionId), ['session-1', 'child', 'session-1'])
})
