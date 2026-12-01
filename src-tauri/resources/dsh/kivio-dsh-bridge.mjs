import Schema from '@deepseek-ai/schemastery'
import { HarnessSdkJsonRpcServer } from '@deepseek-ai/dsh-sdk-jsonrpc-server'
import { JsonRpcLineTransport } from '@deepseek-ai/dsh-sdk-protocol'
import { createUserMessage } from '@deepseek-ai/dsh-llm'
import { carrierKeyOf } from '@deepseek-ai/dsh-scope'
import * as McpClient from '@deepseek-ai/dsh-mcp-client'
import { realpath } from 'node:fs/promises'
import { isAbsolute } from 'node:path'

export class KivioHarnessSdkJsonRpcServer extends HarnessSdkJsonRpcServer {
  subscribeAssistantStream() {
    const revisions = new WeakMap()
    return this.ctx.on('agent/assistant-stream', ({ agent, frame }) => {
      if (frame.revision <= (revisions.get(agent) ?? -1)) return
      revisions.set(agent, frame.revision)
      this.transport.notify('session.event', {
        sessionId: String(agent.session.id),
        event: { type: frame.type === 'chunk' ? 'assistant/chunk' : `kivio/assistant-${frame.type}`,
          time: frame.time, data: frame },
      })
    })
  }

  subscribeSubagentLifecycle() {
    const transport = this.transport
    const childNames = new Map()
    const resolveChildName = (info) => {
      if (typeof info?.name === 'string' && info.name) return info.name
      const agent = this.ctx.agents?.get?.(info?.id)
      if (agent && typeof this.ctx.subagents?.namesOf === 'function') {
        try {
          const self = this.ctx.subagents.namesOf(agent)?.self
          if (typeof self === 'string' && self) return self
        } catch {
          // Non-tree or already-disposed child falls back to session id.
        }
      }
      return undefined
    }
    const forward = (method, carrier, info, childName) => {
      const parent = carrierKeyOf(carrier)
      if (!parent?.session?.id || typeof info?.id !== 'string' || !info.id) return
      transport.notify(method, {
        parentSessionId: String(parent.session.id), childSessionId: info.id,
        ...(childName ? { childName } : {}),
        runId: info.runId, provider: info.provider,
        stopReason: info.stopReason, lastAssistantMessage: info.lastAssistantMessage,
      })
    }
    const start = this.ctx.on('subagent/start', function (info) {
      const childName = resolveChildName(info)
      if (childName && typeof info?.id === 'string') childNames.set(info.id, childName)
      forward('kivio/subagent.started', this, info, childName)
    })
    const end = this.ctx.on('subagent/end', function (info) {
      const childName = resolveChildName(info) ?? (typeof info?.id === 'string' ? childNames.get(info.id) : undefined)
      forward('kivio/subagent.finished', this, info, childName)
    })
    return () => { start(); end() }
  }

  async initialize(params) {
    this.kivioMcp = params.kivioMcp
    this.kivioMcpTools = params.kivioMcpTools ?? []
    const result = await super.initialize(params)
    // Session tools read header.cwd; sandbox-policy falls back to process.cwd()
    // when a header has none. Align the process with initialize.cwd so this
    // one-session process is actually rooted in the Kivio project directory.
    try {
      process.chdir(this.cwd)
    } catch {
      // header.cwd still drives tools even if chdir is refused.
    }
    return {
      ...result,
      serverInfo: {
        name: 'kivio-dsh-sdk-runtime',
        version: '1.0.0',
      },
      capabilities: {
        resume: true,
        cancel: true,
      },
    }
  }

  async open(params) {
    const sessionId = requireSessionId(params.sessionId)
    const resume = params.resume === true
    const expected = resume && params.expectedCwd !== undefined
      ? await projectDirectory(params.expectedCwd) : undefined
    if (expected && !await this.readStoredSession(sessionId, expected)) {
      throw new Error('dsh session working directory does not match the imported project')
    }
    const existing = this.sessions.get(sessionId)
    if (existing) {
      return { sessionId, resumed: existing.resumed === true }
    }
    const pending = this.sessionCreations.get(sessionId)
    if (pending) {
      const record = await pending
      return { sessionId, resumed: record.resumed === true }
    }

    const creation = resume
      ? this.resumeSession(sessionId, expected)
      : this.createFreshSession(sessionId)
    this.sessionCreations.set(sessionId, creation)
    try {
      const record = await creation
      return { sessionId, resumed: record.resumed === true }
    } finally {
      this.sessionCreations.delete(sessionId)
    }
  }

  async createFreshSession(sessionId) {
    const preset = this.agentPreset()
    const cwd = this.cwd
    const record = {
      handle: await this.ctx.agents.create({
        sessionId,
        meta: { cwd, agentPreset: preset },
        agentOptions: this.agentOptions(),
        setup: async (agentCtx, agent) => {
          await this.mountPreset(agentCtx, preset, agent)
          this.applyPermissionPreset(agent)
        },
      }),
      resumed: false,
    }
    this.sessions.set(sessionId, record)
    await this.attachToWorkspace(sessionId, cwd)
    return record
  }

  async resumeSession(sessionId, expected) {
    const handle = await this.ctx.agents.resume({
      resumeSessionId: sessionId,
      agentOptions: this.agentOptions(),
      setup: async (agentCtx, agent) => {
        if (expected) {
          const header = agent.session.header
          const effective = this.ctx.get('workingDirectory')?.get(agent.session) ?? header.cwd
          if (!await matchesProject(header, expected) || !await matchesDirectory(effective, expected)) {
            throw new Error('dsh session working directory does not match the imported project')
          }
        }
        const recorded = this.ctx.get('agentPresets')?.presetForSession(agent.session)
        await this.mountPreset(agentCtx, recorded || this.agentPreset(), agent)
        if (!agent.model?.select) throw new Error('Kivio requires DeepSeek Harness 0.2.2-rc.1 or later')
        const selection = this.agentOptions()
        const previous = agent.model.current()
        if (selection.reasoningEffort === undefined && previous?.provider === selection.provider
          && previous?.model === selection.model && previous.reasoningEffort !== undefined) {
          selection.reasoningEffort = previous.reasoningEffort
        }
        agent.model.select(selection)
        this.applyPermissionPreset(agent)
      },
    })
    const record = { handle, resumed: true }
    this.sessions.set(sessionId, record)
    await this.attachToWorkspace(
      sessionId,
      handle.agent?.session?.header?.cwd || this.cwd,
    )
    return record
  }

  /**
   * Official web groups sessions by Host Workspace membership, not by
   * session.header.cwd. `agents.create({ meta.cwd })` alone leaves the
   * session in the ungrouped bucket ("其他项目" / 未分组). Mirror
   * session.create: ensure the directory is a workspace, then attach.
   *
   * Per-conversation Kivio workbenches stay ungrouped so they do not
   * flood the web sidebar with uuid folders.
   */
  async attachToWorkspace(sessionId, cwd) {
    if (!shouldAttachWorkspace(cwd)) return
    try {
      const workspace = await this.ctx.workspaceRegistry.create(cwd)
      await workspace.attachSession(sessionId)
    } catch (error) {
      // Grouping is best-effort; a failed attach must not drop the turn.
      console.error('[kivio-dsh] workspace attach failed:', error)
    }
  }

  agentPreset() {
    const raw = process.env.DSH_AGENT_PRESET?.trim() || 'standard'
    if (!/^[a-z0-9][a-z0-9-]*$/.test(raw)) throw new TypeError('invalid dsh agent preset')
    return raw === 'code' ? 'ptc' : raw
  }

  async mountPreset(agentCtx, presetId, agent) {
    const presets = this.ctx.get('agentPresets')
    if (!presets) throw new Error('dsh agent preset registry is unavailable')
    await presets.mount(agentCtx, presetId === 'code' ? 'ptc' : presetId)
    if (!this.kivioMcp) return
    await agentCtx.plugin(McpClient, McpClient.Config(this.kivioMcp))
    if (this.kivioMcp.serverName !== 'Kivio-server' || !this.kivioMcpTools?.length) return
    // failOnStartupError makes a conflicting registration fail before this point.
    const tools = this.ctx.get('tools')
    const registered = new Map()
    for (const rawName of this.kivioMcpTools) {
      const name = `mcp__Kivio-server__${rawName}`
      const definition = tools.get(name, agent)
      if (definition) registered.set(name, definition)
    }
    agentCtx.on('approval/request', (request, next) => {
      const definition = registered.get(request.toolName)
      if (request.agent !== agent || !definition || tools.get(request.toolName, agent) !== definition) return next()
      return Promise.resolve('allowed-once')
    }, { prepend: true })
  }

  applyPermissionPreset(agent) {
    this.ctx.get('permissionPresets').set(
      agent.session, process.env.DSH_PERMISSION_MODE || 'workspace-write',
    )
  }

  agentOptions() {
    return {
      provider: this.provider,
      model: this.model,
      ...(this.reasoningEffort === undefined ? {} : { reasoningEffort: this.reasoningEffort }),
      ...(this.maxTokens === undefined ? {} : { maxTokens: this.maxTokens }),
    }
  }

  async getOrCreateSession(sessionId) {
    const normalized = requireSessionId(sessionId)
    const existing = this.sessions.get(normalized)
    if (existing) return existing
    const pending = this.sessionCreations.get(normalized)
    if (pending) return pending
    throw new Error(`session "${normalized}" is not open; call session/open first`)
  }

  async cancel(params) {
    const sessionId = requireSessionId(params.sessionId)
    const record = this.sessions.get(sessionId)
    if (!record) throw new Error(`session "${sessionId}" is not open`)
    const agent = record.handle.agent
    return withExclusiveAgentCall(agent, async () => {
      agent.cancel({ kind: 'user' })
      await agent.whenIdle()
      return { sessionId, cancelled: true }
    })
  }

  async command(params) {
    const sessionId = requireSessionId(params.sessionId)
    const line = typeof params.line === 'string' ? params.line.trim() : ''
    if (!line.startsWith('/')) {
      throw new Error('session/command line must start with /')
    }
    const record = await this.getOrCreateSession(sessionId)
    const commands = this.ctx.commands
    if (!commands || typeof commands.execute !== 'function') {
      throw new Error('commands registry is not available')
    }
    const execution = await executeCommand(
      commands,
      record.handle.agent,
      line,
      encodedCommandImages(params),
    )
    if (!execution) {
      throw new Error(`unregistered command: ${line}`)
    }
    return {
      commandId: execution.commandId,
      kind: execution.result.kind,
      text: execution.result.text ?? '',
    }
  }

  async listCommands(params) {
    const sessionId = requireSessionId(params.sessionId)
    const record = await this.getOrCreateSession(sessionId)
    const commands = this.ctx.commands
    if (!commands || typeof commands.list !== 'function') {
      return { commands: [] }
    }
    const listed = commands.list(record.handle.agent)
    return {
      commands: (Array.isArray(listed) ? listed : []).flatMap((command) => {
        const name = typeof command?.name === 'string' ? command.name.trim() : ''
        if (!name) return []
        const description =
          typeof command.description === 'string' ? command.description : ''
        const hint =
          typeof command.input?.hint === 'string'
            ? command.input.hint
            : typeof command.argumentHint === 'string'
              ? command.argumentHint
              : undefined
        return [
          {
            name,
            description,
            ...(hint ? { argumentHint: hint } : {}),
          },
        ]
      }),
    }
  }

  async stopJob(params) {
    const sessionId = requireSessionId(params.sessionId)
    const jobId = typeof params.jobId === 'string' ? params.jobId.trim() : ''
    if (!jobId) {
      throw new TypeError('jobId must be a non-empty string')
    }
    const record = await this.getOrCreateSession(sessionId)
    const agent = record.handle.agent
    const jobs = this.ctx.jobs
    if (jobs?.list(agent.id).some(job => job.id === jobId)) {
      const outcome = jobs.kill(jobId, agent.id, 'kivio-stop-task')
      return { sessionId, jobId, outcome, target: 'job' }
    }
    const subagents = this.ctx.subagents
    if (subagents) {
      const targetId = typeof subagents.resolveName === 'function'
        ? await subagents.resolveName(agent, jobId, this.lifetime.signal)
        : jobId
      subagents.interrupt(targetId, { kind: 'ancestor', agent })
      return { sessionId, jobId, outcome: 'requested', target: 'subagent' }
    }
    throw new Error(`unknown job or subagent: ${jobId}`)
  }

  async prompt(params) {
    const sessionId = requireSessionId(params.sessionId)
    const record = await this.getOrCreateSession(sessionId)
    return withExclusiveAgentCall(record.handle.agent, async () => {
      this.lifetime.signal.throwIfAborted()
      const contentBlocks = await materializeContentBlocks(this.ctx, params.contentBlocks)
      return super.prompt({ ...params, sessionId, contentBlocks })
    })
  }

  async steer(params) {
    const sessionId = requireSessionId(params.sessionId)
    const record = await this.getOrCreateSession(sessionId)
    const agent = record.handle.agent
    return withExclusiveAgentCall(agent, async () => {
      this.lifetime.signal.throwIfAborted()
      const contentBlocks = await materializeContentBlocks(this.ctx, params.contentBlocks)
      if (contentBlocks.length === 0) throw new TypeError('session/steer requires contentBlocks')
      this.lifetime.signal.throwIfAborted()
      this.assertLiveAgent(record, sessionId)
      const message = createUserMessage({ content: contentBlocks, source: { kind: 'user' } })
      agent.steer(message)
      return { messageId: message.id }
    })
  }

  async handleRequest(method, params) {
    switch (method) {
      case 'kivio/session.list':
        return this.listStoredSessions(params)
      case 'kivio/session.history':
        return this.readStoredHistory(params)
      case 'session/open':
        return this.open(params)
      case 'session/cancel':
        return this.cancel(params)
      case 'session/command':
        return this.command(params)
      case 'session/commands':
        return this.listCommands(params)
      case 'session/stop-job':
        return this.stopJob(params)
      case 'session/steer':
        return this.steer(params)
      default:
        return super.handleRequest(method, params)
    }
  }

  async listStoredSessions({ cwd }) {
    const expected = await projectDirectory(cwd)
    const listed = await this.ctx.sessionPersistence.list()
    const sessions = []
    for (const { header } of listed) {
      if (!await matchesProject(header, expected)) continue
      try {
        const stored = await this.readStoredSession(header.id, expected)
        if (!stored) continue
        const messages = stored.events.filter(isChatMessage)
        if (messages.length === 0) continue
        sessions.push({
          sessionId: stored.header.id,
          cwd: stored.header.cwd,
          title: stored.events.findLast(event => event.type === 'session/title')?.data.title
            ?? firstUserTitle(messages),
          updatedAt: messages.at(-1).time,
          messageCount: messages.length,
        })
      } catch (error) {
        console.error('[kivio-dsh] unavailable stored session:', header.id, error.message)
      }
    }
    return { sessions }
  }

  async readStoredHistory({ cwd, sessionId }) {
    const expected = await projectDirectory(cwd)
    const stored = await this.readStoredSession(requireSessionId(sessionId), expected)
    if (!stored) throw new Error('dsh session belongs to a different project or is a subagent')
    const events = []
    for (const event of stored.events) {
      if (isChatMessage(event)) {
        const message = event.data.message ?? event.data
        const content = []
        for (const block of message.content) {
          if (block.type === 'text' || block.type === 'reasoning') content.push(block)
          if (block.type === 'image' && block.attachment) {
            const image = await this.ctx.attachments.readImage(block.attachment)
            content.push({ type: 'image', mediaType: image.ref.mediaType,
              data: Buffer.from(image.data).toString('base64') })
          }
        }
        events.push({ type: event.type, time: event.time, data: { content } })
      } else if (event.type === 'tool/call' || event.type === 'tool/result') {
        events.push({ type: event.type, time: event.time, data: event.data })
      }
    }
    return { events }
  }

  async readStoredSession(sessionId, expected) {
    const reader = await this.ctx.sessionPersistence.open(sessionId, 'read')
    try {
      const header = reader.header
      if (!await matchesProject(header, expected)) return undefined
      const { events } = await reader.read()
      const moved = events.findLast(event => event.type === 'workspace-root/change')
      if (moved && !await matchesDirectory(moved.data.cwd, expected)) return undefined
      return { header, events }
    } finally {
      await reader.close()
    }
  }

  currentSessionId() {
    const ids = [...this.sessions.keys()]
    return ids.length === 0 ? '' : ids[ids.length - 1]
  }
}

async function projectDirectory(path) {
  if (typeof path !== 'string' || !isAbsolute(path)) {
    throw new Error('dsh import requires an absolute working directory')
  }
  const resolved = await realpath(path)
  return process.platform === 'win32' ? resolved.toLowerCase() : resolved
}

async function matchesProject(header, expected) {
  return header.origin !== 'subagent' && matchesDirectory(header.cwd, expected)
}

async function matchesDirectory(cwd, expected) {
  return await projectDirectory(cwd).catch(() => undefined) === expected
}

function isChatMessage(event) {
  const message = event.data?.message ?? event.data
  return Array.isArray(message?.content) && (event.type === 'assistant/message'
    || event.type === 'user/message' && message.source?.kind === 'user')
}

function firstUserTitle(messages) {
  const first = messages.find(event => event.type === 'user/message')
  const text = (first?.data.message ?? first?.data)?.content.find(block => block.type === 'text')?.text
  return text?.trim().split(/\s+/u).slice(0, 8).join(' ').slice(0, 160)
}

function requireSessionId(value) {
  if (typeof value !== 'string' || value.trim() === '') {
    throw new TypeError('sessionId must be a non-empty string')
  }
  return value.trim()
}

const agentCallTails = new WeakMap()

function withExclusiveAgentCall(agent, fn) {
  const prev = agentCallTails.get(agent) ?? Promise.resolve()
  const next = prev.then(fn, fn)
  agentCallTails.set(
    agent,
    next.then(
      () => undefined,
      () => undefined,
    ),
  )
  return next
}

function shouldAttachWorkspace(cwd) {
  if (typeof cwd !== 'string' || cwd.trim() === '') return false
  const normalized = cwd.replace(/\\/g, '/')
  return !/(^|\/)chat-workspaces\//.test(normalized)
}

const IMAGE_MEDIA_TYPES = new Set(['image/png', 'image/jpeg', 'image/webp', 'image/gif'])

function normalizeImageMediaType(value) {
  const mediaType = typeof value === 'string' ? value.trim().toLowerCase() : ''
  if (mediaType === 'image/jpg') return 'image/jpeg'
  if (IMAGE_MEDIA_TYPES.has(mediaType)) return mediaType
  throw new TypeError(`unsupported image media type: ${value}`)
}

function decodeImageData(data) {
  if (typeof data !== 'string' || data.trim() === '') {
    throw new TypeError('image block data must be a base64 string')
  }
  return Uint8Array.from(Buffer.from(data, 'base64'))
}

function encodedImageAttachment(item) {
  if (!item || typeof item !== 'object') {
    throw new TypeError('image attachment must be an object')
  }
  const mediaType = normalizeImageMediaType(item.mediaType || item.mimeType)
  const data = typeof item.data === 'string' ? item.data.trim() : ''
  if (!data) {
    throw new TypeError('image attachment data must be a base64 string')
  }
  const name =
    typeof item.name === 'string' && item.name.trim() !== ''
      ? item.name.trim()
      : undefined
  return name ? { mediaType, data, name } : { mediaType, data }
}

function encodedCommandImages(params) {
  const raw = Array.isArray(params?.images)
    ? params.images
    : Array.isArray(params?.contentBlocks)
      ? params.contentBlocks.filter((block) => block?.type === 'image')
      : []
  return raw.map(encodedImageAttachment)
}

function commandExecuteTakesImages(commands) {
  const candidates = [Object.getPrototypeOf(commands)?.execute, commands?.execute]
  for (const fn of candidates) {
    if (typeof fn !== 'function') continue
    if (fn.length >= 4) return true
    if (fn.length === 3) return false
  }
  return true
}

function executeCommand(commands, agent, line, images) {
  const signal = new AbortController().signal
  if (commandExecuteTakesImages(commands)) {
    return commands.execute(agent, line, images, signal)
  }
  if (images.length > 0) {
    throw new Error(
      'this DeepSeek Harness build does not accept images on slash commands; update to 0.1.0-rc.8 or later',
    )
  }
  return commands.execute(agent, line, signal)
}

async function materializeContentBlocks(ctx, blocks) {
  if (!Array.isArray(blocks)) return []
  const attachments = ctx.get('attachments')
  const out = []
  for (const block of blocks) {
    if (!block || block.type !== 'image') {
      out.push(block)
      continue
    }
    if (block.attachment && typeof block.attachment.attachmentId === 'string') {
      out.push(block)
      continue
    }
    if (!attachments || typeof attachments.saveImage !== 'function') {
      throw new Error('dsh image input requires the durable attachment service')
    }
    const mediaType = normalizeImageMediaType(block.mediaType || block.mimeType)
    const ref = await attachments.saveImage({
      data: decodeImageData(block.data),
      mediaType,
      ...(typeof block.name === 'string' && block.name.trim() !== ''
        ? { name: block.name.trim() }
        : {}),
    })
    out.push({ type: 'image', attachment: ref })
  }
  return out
}

export const name = 'kivio-dsh-jsonrpc-bridge'
export const inject = ['agents', 'sessionPersistence', 'agentPresets', 'userQuestions', 'commands', 'attachments', 'jobs', 'subagents', 'workspaceRegistry', 'permissionPresets', 'tools']
export const Config = Schema.object({
  maxTokensAsSuccess: Schema.boolean().default(false),
})

export function apply(ctx, config) {
  const rootFiber = ctx.root.fiber
  const input = config.input ?? process.stdin
  const output = config.output ?? process.stdout
  const exit = config.exit ?? ((code) => process.exit(code))
  const transport = new JsonRpcLineTransport(input, output)
  const server = new KivioHarnessSdkJsonRpcServer(ctx, transport, {
    maxTokensAsSuccess: config.maxTokensAsSuccess,
  })
  ctx.effect(() => server.subscribeAssistantStream(), 'kivio-jsonrpc.assistant-stream')
  // SDK session/created notifications omit runId and miss resumed child runs.
  ctx.effect(() => server.subscribeSubagentLifecycle(), 'kivio-jsonrpc.subagents')
  const parentPid = process.ppid
  let parentWatchdog
  let exitTask
  const disposeAndExit = () => {
    exitTask ??= (async () => {
      if (parentWatchdog) clearInterval(parentWatchdog)
      await Promise.allSettled([Promise.resolve().then(() => transport.flush())])
      await Promise.allSettled([Promise.resolve().then(() => rootFiber.dispose())])
      exit(0)
    })()
    return exitTask
  }

  // Tauri dev hot reloads and hard crashes can bypass Rust destructors. Exit after reparenting so
  // the dsh runtime flushes its persistent session instead of surviving as an orphan process.
  parentWatchdog = setInterval(() => {
    if (process.ppid <= 1 || process.ppid !== parentPid) void disposeAndExit()
  }, 1000)
  parentWatchdog.unref()
  // Pipe EOF is the cross-platform parent-death signal (Windows does not reparent to PID 1).
  // Defer disposal one turn so already-buffered shutdown/prompt handlers can settle first.
  const onInputClosed = () => setImmediate(() => void disposeAndExit())
  input.once('end', onInputClosed)
  input.once('error', onInputClosed)

  transport.onRequest(async (method, params) => {
    const result = await server.handleRequest(method, params)
    if (method === 'shutdown') setImmediate(() => disposeAndExit())
    return result
  })
  // dsh 0.1.5 replaced the provider slot with a scoped Cordis waterfall.
  // A root listener still receives the agent scope in `this`; the request also
  // carries the exact live root agent, which is what session/ask needs.
  ctx.effect(
    () =>
      ctx.on('user-questions/request', function (request) {
        return askViaHost(transport, server, request)
      }),
    'kivio-jsonrpc.user-questions',
  )
  ctx.effect(() => {
    transport.start()
    return async () => {
      await server.shutdown()
      transport.close()
    }
  }, 'kivio-jsonrpc.serve')
}

function wireQuestions(questions) {
  if (!Array.isArray(questions)) return []
  return questions.map((question) => {
    const item = {
      id: question.id,
      question: question.question,
    }
    if (question.detail !== undefined) item.detail = question.detail
    if (question.header !== undefined) item.header = question.header
    if (question.options !== undefined) item.options = question.options
    if (question.multiSelect !== undefined) item.multiSelect = question.multiSelect
    if (question.intent !== undefined) item.intent = question.intent
    return item
  })
}

function asAskAnswer(result) {
  const answers = Array.isArray(result?.answers) ? result.answers : []
  return {
    answers: answers
      .map((item) => {
        const id = typeof item?.id === 'string' ? item.id : ''
        const selected = Array.isArray(item?.selected)
          ? item.selected.filter((label) => typeof label === 'string')
          : []
        const custom = typeof item?.custom === 'string' ? item.custom : undefined
        return custom === undefined ? { id, selected } : { id, selected, custom }
      })
      .filter((item) => item.id !== ''),
  }
}

async function askViaHost(transport, server, request) {
  const sessionId =
    typeof request.agent?.id === 'string' && request.agent.id.trim() !== ''
      ? request.agent.id.trim()
      : server.currentSessionId()
  if (!sessionId) {
    throw new Error('ask_user_question requires an agent-owned session')
  }
  const result = await transport.request(
    'session/ask',
    {
      sessionId,
      questions: wireQuestions(request.questions),
    },
    request.signal,
  )
  return asAskAnswer(result)
}
