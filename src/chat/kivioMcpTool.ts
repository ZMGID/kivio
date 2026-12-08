import { parsedRecord, record, text } from '../api/subagents'
import type { ToolCallRecord } from './types'

const prefix = /^(?:Run |Running |Calling )?(?:(?:mcp__|mcp_)?kivio[-_]server(?:__|[./_])|(?:mcp__|mcp_)?kivio(?:__|[./]))([a-z0-9_]+)(?: \(MCP\))?$/i
const isKivioServer = (value: unknown) => typeof value === 'string' && /^(kivio[-_]server|kivio)$/i.test(value)
const geminiDispatcherId = /^mcp_Kivio-server_tool_call__mcp_Kivio-server_tool_call_\d+_\d+$/
const nativeOrchestrationTools = new Set([
  'orchestrator_capabilities',
  'delegate_task',
  'create_threads',
  'task_status',
  'task_cancel',
  'kivio_thread_list',
  'kivio_thread_read',
  'kivio_thread_search',
  'kivio_thread_update',
  'kivio_thread_organize',
  'kivio_thread_configure',
  'kivio_thread_transfer',
  'kivio_thread_wait',
  'kivio_thread_launch',
  'kivio_thread_send',
  'kivio_thread_interrupt',
  'kivio_thread_queue',
  'kivio_submit_output',
  'tool_search',
  'tool_call',
  'bot_send',
  'bot_items',
  'bot_memory_forget',
  'schedule',
  'kivio_schedule_webhook',
])

type Invocation = { name: string; args: Record<string, unknown>; nestedStatus?: 'running' | 'completed' | 'error' }

function invocation(name: string, args: Record<string, unknown>): Invocation | null {
  if (name.toLowerCase() === 'tool_call') {
    return typeof args.name === 'string' ? { name: args.name, args: parsedRecord(args.arguments) } : null
  }
  return { name: name.toLowerCase(), args }
}

function codeModeSchedule(structured: Record<string, unknown>): Invocation | null {
  const calls = record(record(structured.rawOutput).metadata).toolCalls
  if (!Array.isArray(calls)) return null
  let schedule: Invocation | null = null
  for (const entry of calls) {
    const { tool, input, status } = record(entry)
    const name = prefix.exec(text(tool))?.[1]
    if (name === 'tool_search') continue
    if (!name || schedule || (status !== 'running' && status !== 'completed' && status !== 'error')) return null
    const call = invocation(name, record(input))
    if (call?.name !== 'schedule' && call?.name !== 'kivio_schedule_webhook') return null
    schedule = { ...call, nestedStatus: status }
  }
  return schedule
}

const invocationCache = new WeakMap<ToolCallRecord, {
  rawName: string
  source: unknown
  serverId: unknown
  serverName: unknown
  rawArgs: unknown
  rawStructured: unknown
  value: Invocation | null
}>()

function computeKivioMcpInvocation(
  tool: ToolCallRecord,
  rawName: string,
  serverId: unknown,
  serverName: unknown,
  rawArgs: unknown,
  rawStructured: unknown,
): Invocation | null {
  const structured = record(rawStructured)
  const bareNative = tool.source === 'native' ? rawName.replace(/^native__/, '').toLowerCase() : ''
  const hasKivioServer = tool.source !== 'native'
    && (isKivioServer(serverId) || isKivioServer(serverName))
  const acp = structured.sessionUpdate === 'tool_call' || structured.sessionUpdate === 'tool_call_update'

  let resolvedInput: Record<string, unknown> | undefined
  let resolvedArgs: Record<string, unknown> | undefined
  const getInput = () => (resolvedInput ??= parsedRecord(rawArgs))
  const getArgs = () => {
    if (resolvedArgs) return resolvedArgs
    const input = getInput()
    resolvedArgs = record(structured.rawInput ?? input.rawInput ?? (Object.keys(input).length || 'kivioMcpResult' in structured ? input : structured))
    return resolvedArgs
  }

  if (bareNative && nativeOrchestrationTools.has(bareNative)) {
    return invocation(bareNative, getArgs())
  }
  if (bareNative === 'write' && (typeof rawArgs !== 'string' || rawArgs.includes('tool:'))) {
    const input = getInput()
    if (typeof input.path === 'string' && input.path.trim().startsWith('tool://')) {
      const onDemandName = input.path.trim().slice('tool://'.length).trim().toLowerCase()
      if (nativeOrchestrationTools.has(onDemandName)) {
        return invocation(onDemandName, parsedRecord(input.content))
      }
    }
  }
  if (acp && tool.source === 'external_cli') {
    const metadata = record(record(structured._meta)['x.ai/tool'])
    if (metadata.name === 'use_tool' && metadata.namespace === 'grok_build') {
      const args = getArgs()
      const inner = /^Kivio-server__([a-z0-9_]+)$/.exec(text(args.tool_name))?.[1]
      return inner ? invocation(inner, record(args.tool_input)) : null
    }
    if (geminiDispatcherId.test(text(structured.toolCallId))) {
      const input = getInput()
      if (structured.rawInput || input.rawInput) return invocation('tool_call', getArgs())
      // Gemini sends a display title without raw input. The qualified call ID identifies the dispatcher.
      if (/^tool_call\(name: schedule(?:,|\))/.test(text(structured.title))) return { name: 'schedule', args: {} }
      return null
    }
  }
  const name = (acp ? [rawName, structured.name, structured.toolName] : [rawName])
    .map(candidate => typeof candidate === 'string' ? prefix.exec(candidate)?.[1] : undefined)
    .find(Boolean) ?? (hasKivioServer ? rawName : '')
  if (!name) return acp && tool.source === 'external_cli' && (rawName === 'execute' || structured.name === 'execute')
    ? codeModeSchedule(structured) : null
  const input = getInput()
  if (acp && name === 'tool_call' && !structured.rawInput && !input.rawInput && structured.status === 'pending') {
    const blocks = structured.content
    if (Array.isArray(blocks) && blocks.length === 1) {
      const content = record(record(blocks[0]).content)
      if (content.type === 'text') return invocation(name, parsedRecord(content.text))
    }
  }
  return invocation(name, getArgs())
}

export function kivioMcpInvocation(tool: ToolCallRecord): Invocation | null {
  const rawName = tool.tool_name || tool.toolName || tool.name || ''
  const serverId = tool.server_id ?? tool.serverId
  const serverName = tool.server_name ?? tool.serverName
  const rawArgs = tool.arguments ?? tool.args ?? tool.input
  const rawStructured = tool.structured_content ?? tool.structuredContent
  const cached = invocationCache.get(tool)
  if (
    cached
    && cached.rawName === rawName
    && cached.source === tool.source
    && cached.serverId === serverId
    && cached.serverName === serverName
    && cached.rawArgs === rawArgs
    && cached.rawStructured === rawStructured
  ) {
    return cached.value
  }
  const value = computeKivioMcpInvocation(tool, rawName, serverId, serverName, rawArgs, rawStructured)
  invocationCache.set(tool, {
    rawName,
    source: tool.source,
    serverId,
    serverName,
    rawArgs,
    rawStructured,
    value,
  })
  return value
}

function recordedResult(tool: ToolCallRecord): unknown {
  return tool.result_preview ?? tool.resultPreview ?? tool.result ?? tool.output
}

function readWireResult(raw: unknown) {
  let payload = raw
  if (typeof raw === 'string') {
    try { payload = JSON.parse(raw) }
    catch { return { text: raw, data: undefined } }
  }
  const envelope = record(payload)
  const blocks = Array.isArray(payload) ? payload : envelope.content
  if (Array.isArray(blocks)) {
    const content = blocks.map(record).filter(block => block.type === 'text')
      .map(block => text(block.text)).filter(Boolean).join('\n')
    return { text: content, data: envelope.structuredContent ?? parsedRecord(content) }
  }
  return { text: typeof raw === 'string' ? raw : undefined, data: envelope.structuredContent ?? envelope }
}

export function kivioMcpResultText(tool: ToolCallRecord): string | undefined {
  const structured = record(tool.structured_content ?? tool.structuredContent)
  return typeof structured.kivioMcpText === 'string'
    ? structured.kivioMcpText : readWireResult(recordedResult(tool)).text
}

export function kivioMcpResult(tool: ToolCallRecord): Record<string, unknown> | undefined {
  const structured = record(tool.structured_content ?? tool.structuredContent)
  const result = record(structured.kivioMcpResult ?? readWireResult(recordedResult(tool)).data)
  return Object.keys(result).length ? result : undefined
}

export function kivioMcpResultFailed(tool: ToolCallRecord): boolean {
  return parsedRecord(recordedResult(tool)).isError === true
}

const specialLabels: Record<string, string> = {
  tool_search: 'Find Kivio tools',
  tool_call: 'Call Kivio tool',
  orchestrator_capabilities: 'List available agents',
  delegate_task: 'Delegate task',
  task_status: 'Check task status',
  schedule: 'Manage scheduled tasks',
  kivio_environment: 'Inspect Kivio environment',
  kivio_theme: 'Read Kivio theme',
  kivio_ask_user: 'Ask user',
  kivio_secret_file: 'Use approved secret file',
  kivio_environment_links: 'List linked environments',
  kivio_attachment_prepare_upload: 'Prepare attachment upload',
  kivio_thread_send_attachments: 'Send attachments to conversation',
  kivio_submit_output: 'Submit task output',
  kivio_pending_request: 'Manage pending interaction',
  html_render: 'Render HTML',
  html_preview: 'Preview HTML',
}

const actionLabels: Record<string, Record<string, string>> = {
  kivio_thread_queue: {
    list: 'List queued messages', read: 'Read queued message', edit: 'Edit queued message',
    cancel: 'Cancel queued message', promote_to_steer: 'Send queued message as steer', reorder: 'Reorder queued messages',
  },
  kivio_pending_request: { list: 'List pending interactions', respond: 'Respond to pending interaction' },
  schedule: { list: 'List scheduled tasks' },
  kivio_schedule_webhook: {
    status: 'Check schedule webhook',
    create: 'Enable schedule webhook',
    revoke: 'Revoke schedule webhook',
  },
  bot_send: { list: 'List bots', items: 'List bot items', chats: 'List bot chats' },
  bot_items: { list: 'List items', get: 'Read item' },
}

const suffixAction = /^(.+)_(list|read|search|create|update|delete|clone|launch|configure|organize|transfer|send|wait|interrupt|cancel|status|stop|open|close|screenshot|discard|link|unlink|handoff|review|respond|merge|rerun)$/

function pullRequestNumber(name: string, args: Record<string, unknown>): number | undefined {
  const number = args.number
  if (/(^|_)pull_request(?:_|$)/.test(name) && typeof number === 'number' && Number.isSafeInteger(number) && number > 0) {
    return number
  }
}

export function kivioMcpWorkLabel(name: string, args: Record<string, unknown>): string {
  if (name === 'kivio_theme') {
    if (Object.hasOwn(args, 'publish')) return 'Publish Kivio theme'
    if (Object.hasOwn(args, 'appearance') || Object.hasOwn(args, 'color')) return 'Update Kivio theme'
  }
  const action = text(args.action)
  const actions = Object.hasOwn(actionLabels, name) ? actionLabels[name] : undefined
  const known = actions && Object.hasOwn(actions, action) ? actions[action]
    : Object.hasOwn(specialLabels, name) ? specialLabels[name] : undefined
  if (known) return known
  const raw = name.replace(/^kivio_/, '')
  const match = suffixAction.exec(raw)
  const verbAndObject = (match ? `${match[2]}_${match[1]}` : raw).replaceAll('_', ' ')
  const words = (pullRequestNumber(name, args) ? verbAndObject.replace(/\bpull request\b/g, 'PR') : verbAndObject)
    .replace(/\bpr\b/g, 'PR').replace(/\bci\b/g, 'CI').replace(/\bhtml\b/g, 'HTML')
  return words.charAt(0).toUpperCase() + words.slice(1)
}

export function kivioMcpWorkTarget(name: string, args: Record<string, unknown>): string {
  const number = pullRequestNumber(name, args)
  if (number) return `#${number}`
  if (name === 'delegate_task') {
    const target = record(args.target)
    const agent = text(target.agent) || text(args.agent)
    const subject = text(args.title) || text(args.task)
    return [agent, subject].filter(Boolean).join(' · ')
  }
  if (name === 'create_threads') {
    const entries = Array.isArray(args.threads) ? args.threads : Array.isArray(args.tasks) ? args.tasks : null
    if (entries && entries.length > 0) {
      if (entries.length === 1) {
        const single = record(entries[0])
        return [text(single.agent), text(single.title) || text(single.prompt) || text(single.task)].filter(Boolean).join(' · ') || '1 thread'
      }
      return `${entries.length} threads`
    }
  }
  if (name === 'kivio_thread_wait' && Array.isArray(args.thread_ids) && args.thread_ids.length > 1) {
    return `${args.thread_ids.length} threads`
  }
  const singleThreadId = Array.isArray(args.thread_ids) && args.thread_ids.length === 1
    ? args.thread_ids[0]
    : undefined
  return [
    args.title,
    args.name,
    args.query,
    args.search,
    args.url,
    args.workflow,
    args.key,
    args.view,
    args.text,
    args.task_id,
    args.thread_id,
    singleThreadId,
  ]
    .map(text).find(value => value.trim()) ?? ''
}
