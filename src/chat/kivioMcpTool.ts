import { parsedRecord, record, text } from '../api/subagents'
import type { ToolCallRecord } from './types'

const prefix = /^(?:Run )?(?:mcp__|mcp_)?(?:kivio-server|kivio)(?:__|[./_])([a-z0-9_]+)$/i
const isKivioServer = (value: unknown) => typeof value === 'string' && /^(kivio-server|kivio)$/i.test(value)

export function kivioMcpInvocation(tool: ToolCallRecord): { name: string; args: Record<string, unknown> } | null {
  const rawName = tool.tool_name || tool.toolName || tool.name || ''
  const structured = record(tool.structured_content ?? tool.structuredContent)
  const hasKivioServer = isKivioServer(tool.server_id ?? tool.serverId)
    || isKivioServer(tool.server_name ?? tool.serverName)
  const name = [rawName, structured.name, structured.toolName]
    .map(candidate => typeof candidate === 'string' ? prefix.exec(candidate)?.[1] : undefined)
    .find(Boolean) ?? (hasKivioServer ? rawName : '')
  if (!name) return null
  const input = parsedRecord(tool.arguments ?? tool.args ?? tool.input)
  const args = record(input.rawInput ?? structured.rawInput ?? input)
  if (name.toLowerCase() === 'tool_call') {
    return typeof args.name === 'string' ? { name: args.name, args: record(args.arguments) } : null
  }
  return { name: name.toLowerCase(), args }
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
  schedule: {
    list: 'List scheduled tasks', create: 'Create scheduled task', update: 'Update scheduled task',
    delete: 'Delete scheduled task', run_now: 'Run scheduled task',
  },
  kivio_thread_queue: {
    list: 'List queued messages', read: 'Read queued message', edit: 'Edit queued message',
    cancel: 'Cancel queued message', promote_to_steer: 'Send queued message as steer', reorder: 'Reorder queued messages',
  },
  kivio_pending_request: { list: 'List pending interactions', respond: 'Respond to pending interaction' },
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
  return [args.title, args.name, args.query, args.url, args.workflow, args.key]
    .map(text).find(value => value.trim()) ?? ''
}
