import { parsedRecord, record, subagentProgress, text } from '../api/subagents'
import { formatTokensK } from '../utils/tokens'
import { externalSubagentInput, resumedSubagentName, toolRecordId, type LifecycleSubagentProvider } from './segments'
import { normalizeToolCallStatus } from './toolStatus'
import type { SharedSubagentMember } from './SharedSubagentGroup'
import type { ToolCallRecord } from './types'

const providerLabels: Record<LifecycleSubagentProvider, readonly [string, string]> = {
  codex: ['Codex 子代理', 'Codex subagent'],
  claude: ['Claude 子代理', 'Claude subagent'],
  opencode: ['OpenCode 子代理', 'OpenCode subagent'],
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
  const args = provider === 'opencode' ? record(input.rawInput) : input
  const structured = record(toolCall.structured_content ?? toolCall.structuredContent)
  const progress = record(structured.subagentProgress)
  const resultPreview = text(structured.result) || text(toolCall.result_preview ?? toolCall.resultPreview ?? toolCall.result ?? toolCall.output)
  // shortcut: OpenCode ACP 尚未订阅跨回合子会话终态，接入该通道前，后台派出回执保持运行中。
  const receipt = provider === 'opencode'
    ? record(record(structured.rawOutput ?? input.rawOutput).metadata).status === 'running'
    : isLaunchReceipt(resultPreview)
  const status = normalizeToolCallStatus(toolCall.status)
  const unrecorded = (provider === 'codex' || provider === 'claude') && receipt && status === 'completed'
  const state = status === 'error' ? 'failed' : status === 'cancelled' ? 'cancelled'
    : unrecorded ? 'unknown' : receipt || status === 'running' || status === 'pending' ? 'running' : 'completed'
  const usage = record(structured.usage)
  const durationMs = subagentProgress(progress)?.durationMs ?? (receipt ? undefined : toolCall.duration_ms ?? toolCall.durationMs)
  const output = receipt ? '' : provider === 'opencode'
    ? (/^<subagent\b[^>]*>\s*([\s\S]*?)\s*<\/subagent>$/.exec(resultPreview.trim())?.[1] ?? resultPreview)
    : resultPreview
  return {
    id: toolRecordId(toolCall),
    provider: provider === 'external' ? text(input.provider) : provider,
    name: text(args.description) || (structured.type === 'subagent' ? text(structured.name) : '')
      || text(args.name) || resumedSubagentName(toolCall) || text(progress.name)
      || text(args.subagent_type) || text(args.agent) || providerLabels[provider][zh ? 0 : 1],
    task: text(args.prompt) || text(args.message),
    model: text(structured.model) || text(progress.model) || text(args.model),
    usage: [['↑', usage.inputTokens], ['↓', usage.outputTokens]].flatMap(([label, value]) =>
      typeof value === 'number' && Number.isFinite(value) && value >= 0 ? [`${label}${formatTokensK(value)}`] : []).join(' '),
    state,
    startedAt: toolCall.started_at ?? toolCall.startedAt,
    completedAt: receipt ? undefined : toolCall.completed_at ?? toolCall.completedAt,
    durationMs,
    progress: { ...progress,
      preview: output ? (state === 'running' ? output : undefined) : progress.preview,
      tokens: progress.tokens ?? usage.totalTokens,
      durationMs,
    },
    result: state === 'running' ? undefined : output,
    error: toolCall.error || text(structured.error),
    note: unrecorded ? (zh ? '这条旧记录没有保存后台子代理的结果，无法确认完成状态。'
      : 'This older record did not save the background subagent\'s result, so its final status is unknown.') : undefined,
  }
}
