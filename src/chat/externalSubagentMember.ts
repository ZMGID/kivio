import { createContext } from 'react'
import { parsedRecord, record, subagentProgress, text } from '../api/subagents'
import { formatTokensK } from '../utils/tokens'
import { externalSubagentInput, geminiSubagentTitle, resumedSubagentName, toolRecordId, toolRecordRawName, type LifecycleSubagentProvider } from './segments'
import { normalizeToolCallStatus } from './toolStatus'
import type { SharedSubagentMember } from './SharedSubagentGroup'
import type { ToolCallRecord } from './types'

export const ExternalSubagentRuntimeContext = createContext<string | undefined>(undefined)

const providerLabels: Record<LifecycleSubagentProvider, readonly [string, string]> = {
  codex: ['Codex 子代理', 'Codex subagent'],
  claude: ['Claude 子代理', 'Claude subagent'],
  grok: ['Grok 子代理', 'Grok subagent'],
  opencode: ['OpenCode 子代理', 'OpenCode subagent'],
  gemini: ['Gemini 子代理', 'Gemini subagent'],
  kimi: ['Kimi 子代理', 'Kimi subagent'],
  pi: ['Pi 子代理', 'Pi subagent'],
  hermes: ['Hermes 子代理', 'Hermes subagent'],
  dsh: ['DSH 子代理', 'DSH subagent'],
  antigravity: ['Antigravity 子代理', 'Antigravity subagent'],
  external: ['子代理', 'Subagent'],
}

function isLaunchReceipt(resultPreview: string): boolean {
  const trimmed = resultPreview.trim()
  return trimmed.startsWith('started subagent ') || trimmed.includes('Async agent launched successfully.')
    || Boolean(text(parsedRecord(trimmed).resumedAgentId))
    || trimmed.startsWith('started background subagent job ')
    || trimmed.startsWith('started background subagent task ')
}

export function externalSubagentMember({ toolCall, provider, zh }: {
  toolCall: ToolCallRecord; provider: LifecycleSubagentProvider; zh: boolean
}): SharedSubagentMember {
  const input = externalSubagentInput(toolCall)
  const rawArgs = parsedRecord(toolCall.arguments ?? toolCall.args ?? toolCall.input)
  const hasAcpEnvelope = rawArgs.sessionUpdate === 'tool_call' || rawArgs.sessionUpdate === 'tool_call_update'
  const args = input.rawInput != null ? record(input.rawInput)
    : input.args != null && typeof input.args === 'object' && !Array.isArray(input.args) ? record(input.args)
    : !hasAcpEnvelope && Object.keys(rawArgs).length > 0 ? rawArgs : input
  const acpEnvelopeArgs = args === input && (input.sessionUpdate === 'tool_call' || input.sessionUpdate === 'tool_call_update')
  const title = text(input.title) || toolRecordRawName(toolCall)
  const gemini = provider === 'gemini' ? geminiSubagentTitle(title) : null
  const hermesTask = provider === 'hermes' && Array.isArray(input.content)
    ? input.content.map(block => text(record(record(block).content).text)).filter(Boolean).join('\n') : ''
  const batch = args.tasks ?? args.chain ?? args.Subagents ?? args.items
  const singleAntigravityEntry = provider === 'antigravity' && Array.isArray(batch) && batch.length === 1
    ? record(batch[0]) : null
  const singleAntigravityRole = singleAntigravityEntry ? text(singleAntigravityEntry.Role) : ''
  const antigravityType = provider === 'antigravity'
    ? text(args.TypeName) || text(args.type_name) || (singleAntigravityEntry ? text(singleAntigravityEntry.TypeName) : '')
    : ''
  const batchTasks = Array.isArray(batch) ? batch.map(item => {
    if (typeof item === 'string') return item.trim()
    const entry = record(item)
    return [text(entry.agent) || text(entry.Role) || text(entry.id),
      text(entry.task) || text(entry.Prompt) || text(entry.prompt)].filter(Boolean).join(' — ')
  }).filter(Boolean).join('\n\n') : ''
  const structured = record(toolCall.structured_content ?? toolCall.structuredContent)
  const progress = record(structured.subagentProgress)
  const rawResultPreview = text(structured.result) || (provider === 'antigravity' ? text(input.rawOutput) : '')
    || text(toolCall.result_preview ?? toolCall.resultPreview ?? toolCall.result ?? toolCall.output)
  const echoedAntigravityTitle = provider === 'antigravity'
    && /^(?:Running|Run) (?:start_subagent|invoke_subagent|swarm)\??$/.test(rawResultPreview.trim())
  const resultPreview = echoedAntigravityTitle ? '' : rawResultPreview
  const resultText = resultPreview.trim()
  // shortcut: OpenCode ACP 尚未订阅跨回合子会话终态，接入该通道前，后台派出回执保持运行中。
  const launchOnly = provider === 'opencode'
    ? record(record(structured.rawOutput ?? input.rawOutput).metadata).status === 'running'
    : provider === 'grok' ? input.provider !== 'grok' && resultPreview.startsWith('Subagent started in background.')
      : provider === 'kimi' ? args.run_in_background === true
        : provider === 'antigravity'
          ? title.includes('start_subagent') || text(input.name) === 'start_subagent'
            || resultText === 'tool' || /^Started\b/i.test(resultText)
      : isLaunchReceipt(resultPreview)
  const status = normalizeToolCallStatus(toolCall.status)
  const receipt = launchOnly && status !== 'error' && status !== 'cancelled' && status !== 'skipped'
  const unrecorded = provider !== 'opencode' && provider !== 'external' && receipt && status === 'completed'
  const state = status === 'error' ? 'failed' : status === 'cancelled' || status === 'skipped' ? 'cancelled'
    : unrecorded ? 'unknown' : receipt || status === 'running' || status === 'pending' ? 'running' : 'completed'
  const usage = record(structured.usage)
  const durationMs = subagentProgress(progress)?.durationMs ?? (receipt ? undefined : toolCall.duration_ms ?? toolCall.durationMs)
  const startedAtSeconds = toolCall.started_at ?? toolCall.startedAt
  const completedAtSeconds = toolCall.completed_at ?? toolCall.completedAt
  const output = receipt && status === 'completed' ? '' : provider === 'grok' && status !== 'running' && status !== 'pending'
    ? text(progress.preview) || resultPreview
    : provider === 'opencode'
    ? (/^<subagent\b[^>]*>\s*([\s\S]*?)\s*<\/subagent>$/.exec(resultPreview.trim())?.[1] ?? resultPreview)
    : resultPreview
  const name = gemini?.[1] || text(args.description) || (structured.type === 'subagent' ? text(structured.name) : '')
    || (acpEnvelopeArgs ? '' : text(args.name)) || resumedSubagentName(toolCall) || text(progress.name)
    || text(args.subagent_type) || text(args.agent) || text(args.Role) || text(args.role) || singleAntigravityRole
    || antigravityType || (provider === 'hermes' ? /^delegate_task:\s+(.+)$/.exec(title)?.[1] : '')
    || providerLabels[provider][zh ? 0 : 1]
  const rawModel = text(structured.model) || text(progress.model) || text(args.model) || text(args.Model)
    || (singleAntigravityEntry ? text(singleAntigravityEntry.Model) : '')
  const antigravityWorkspace = provider === 'antigravity' ? text(args.Workspace) || text(args.workspace) : ''
  const model = provider === 'antigravity'
    ? [
      antigravityType && antigravityType !== name ? antigravityType : '',
      rawModel && rawModel !== 'inherit' ? rawModel : '',
      antigravityWorkspace && antigravityWorkspace !== 'inherit' ? antigravityWorkspace : '',
    ].filter(Boolean).join(' · ')
    : rawModel
  return {
    id: toolRecordId(toolCall),
    provider: provider === 'external' ? text(input.provider) : provider,
    name,
    task: [text(args.prompt) || text(args.message) || text(args.task) || text(args.Prompt) || text(args.brief) || text(args.goal)
      || gemini?.[2] || hermesTask.replace(/^Delegating task:\s*/, '') || text(args.prompt_template), batchTasks].filter(Boolean).join('\n\n'),
    model,
    usage: [['↑', usage.inputTokens], ['↓', usage.outputTokens]].flatMap(([label, value]) =>
      typeof value === 'number' && Number.isFinite(value) && value >= 0 ? [`${label}${formatTokensK(value)}`] : []).join(' '),
    state,
    startedAt: startedAtSeconds == null ? undefined : startedAtSeconds * 1000,
    completedAt: receipt || completedAtSeconds == null ? undefined : completedAtSeconds * 1000,
    durationMs,
    progress: { ...progress,
      preview: output ? (state === 'running' ? output : undefined) : progress.preview,
      tokens: progress.tokens ?? usage.totalTokens,
      durationMs,
    },
    result: state === 'running' ? undefined : output,
    error: toolCall.error || text(structured.error),
    note: unrecorded ? (zh ? '此记录只有派发回执，子代理的最终状态未知。'
      : 'The launch was reported. The subagent’s final status is unknown.') : undefined,
  }
}
