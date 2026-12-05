import { createContext } from 'react'
import { parsedRecord, record, subagentProgress, text } from '../api/subagents'
import { formatTokensK } from '../utils/tokens'
import { externalSubagentInput, geminiSubagentTitle, lifecycleSubagentProvider, resumedSubagentName, toolRecordId, toolRecordRawName, type LifecycleSubagentProvider } from './segments'
import { normalizeToolCallStatus } from './toolStatus'
import type { SharedSubagentMember } from './SharedSubagentGroup'
import type { ToolCallRecord } from './types'

export const ExternalSubagentRuntimeContext = createContext<string | undefined>(undefined)

const turnScopedSubagentProviders = new Set<LifecycleSubagentProvider>([
  'antigravity', 'gemini', 'hermes', 'opencode', 'kimi', 'pi',
])

export function normalizeStoppedExternalSubagent(toolCall: ToolCallRecord, externalAgentId?: string): ToolCallRecord {
  if (toolCall.status !== 'running' && toolCall.status !== 'pending') return toolCall
  const structured = record(toolCall.structured_content ?? toolCall.structuredContent)
  if (text(structured.backgroundTaskId)) return toolCall
  const provider = lifecycleSubagentProvider(toolCall, externalAgentId)
  return provider && turnScopedSubagentProviders.has(provider) ? { ...toolCall, status: 'cancelled' } : toolCall
}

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

function isKimiRunningReceipt(resultText: string): boolean {
  return /^task_id:\s*\S+[\s\S]*?\nstatus:\s*running\b/m.test(resultText)
}

function unwrapOpenCodeOutput(raw: string): string {
  const trimmed = raw.trim()
  const subagentTag = /^<subagent\b[^>]*>\s*([\s\S]*?)\s*<\/subagent>$/.exec(trimmed)
  if (subagentTag) return subagentTag[1]
  const taskResultTag = /<task_result>\s*([\s\S]*?)\s*<\/task_result>/.exec(trimmed)
  if (taskResultTag) return taskResultTag[1]
  return trimmed.replace(/^task_id:\s*\S+[^\n]*\n+/, '') || raw
}

function unwrapKimiOutput(raw: string): string {
  const trimmed = raw.trim()
  if (/^agent_id:\s*\S+/m.test(trimmed)) {
    const summaryMarker = '\n[summary]\n'
    const idx = trimmed.indexOf(summaryMarker)
    if (idx >= 0) {
      return trimmed
        .slice(idx + summaryMarker.length)
        .replace(/(?:\n+(?:resume_hint|next_step):\s*[^\n]*)+$/g, '')
        .trim()
    }
  }
  return raw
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
  const structured = record(toolCall.structured_content ?? toolCall.structuredContent)
  const piDetails = provider === 'pi' ? record(args.details ?? structured.details) : {}
  const piResults = Array.isArray(piDetails.results) ? piDetails.results.map(record) : []
  const title = text(input.title) || toolRecordRawName(toolCall)
  const gemini = provider === 'gemini' ? geminiSubagentTitle(title) : null
  const kimiTitle = provider === 'kimi'
    ? /^Launching (?:background )?(?:agent swarm|(\S+) agent)(?::\s*(.+))?$/i.exec(title)
    : null
  const hermesTask = provider === 'hermes' && Array.isArray(input.content)
    ? input.content.map(block => text(record(record(block).content).text)).filter(Boolean).join('\n') : ''
  const batch = args.tasks ?? args.chain ?? args.Subagents ?? args.items
  const singleAntigravityEntry = provider === 'antigravity' && Array.isArray(batch) && batch.length === 1
    ? record(batch[0]) : null
  const singleAntigravityRole = singleAntigravityEntry ? text(singleAntigravityEntry.Role) : ''
  const antigravityType = provider === 'antigravity'
    ? text(args.TypeName) || text(args.type_name) || (singleAntigravityEntry ? text(singleAntigravityEntry.TypeName) : '')
    : ''
  const resumeAgentMap = provider === 'kimi' && args.resume_agent_ids != null
    && typeof args.resume_agent_ids === 'object' && !Array.isArray(args.resume_agent_ids)
    ? Object.entries(record(args.resume_agent_ids))
        .map(([item, id]) => [item.trim(), text(id)].filter(Boolean).join(' — '))
        .filter(Boolean)
        .join('\n\n')
    : ''
  const piBatchTasks = piResults.length > 1
    ? piResults.map(entry => [text(entry.agent), text(entry.task)].filter(Boolean).join(' — ')).filter(Boolean).join('\n\n')
    : ''
  const batchTasks = Array.isArray(batch) ? batch.map(item => {
    if (typeof item === 'string') return item.trim()
    const entry = record(item)
    return [text(entry.agent) || text(entry.Role) || text(entry.id),
      text(entry.task) || text(entry.Prompt) || text(entry.prompt)].filter(Boolean).join(' — ')
  }).filter(Boolean).join('\n\n') : (resumeAgentMap || piBatchTasks)
  const progress = record(structured.subagentProgress)
  const piFallbackOutput = piResults.map(entry => text(entry.output)).filter(Boolean).join('\n\n')
  const rawResultPreview = text(structured.result) || (provider === 'antigravity' ? text(input.rawOutput) : '')
    || text(toolCall.result_preview ?? toolCall.resultPreview ?? toolCall.result ?? toolCall.output)
    || piFallbackOutput
  const echoedAntigravityTitle = provider === 'antigravity'
    && /^(?:Running|Run) (?:start_subagent|invoke_subagent|swarm)\??$/.test(rawResultPreview.trim())
  const resultPreview = echoedAntigravityTitle ? '' : rawResultPreview
  const resultText = resultPreview.trim()
  const rawOutputMeta = record(record(structured.rawOutput ?? input.rawOutput).metadata)
  // shortcut: OpenCode ACP 尚未订阅跨回合子会话终态，接入该通道前，后台派出回执保持运行中。
  const launchOnly = provider === 'opencode'
    ? rawOutputMeta.status === 'running'
    : provider === 'grok' ? input.provider !== 'grok' && resultPreview.startsWith('Subagent started in background.')
      : provider === 'kimi' ? args.run_in_background === true || isKimiRunningReceipt(resultText)
        : provider === 'pi' ? isLaunchReceipt(resultPreview) || (Boolean(text(piDetails.asyncId)) && piResults.length === 0)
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
  const kimiStreamingArgs = provider === 'kimi' && state === 'running' && resultText.startsWith('{')
  const output = receipt || kimiStreamingArgs ? ''
    : provider === 'grok' && status !== 'running' && status !== 'pending'
      ? text(progress.preview) || resultPreview
      : provider === 'opencode' ? unwrapOpenCodeOutput(resultPreview)
      : provider === 'kimi' ? unwrapKimiOutput(resultPreview)
      : resultPreview
  const singlePiAgent = piResults.length === 1 ? text(piResults[0].agent) : ''
  const singlePiModel = piResults.length === 1 ? text(piResults[0].model) : ''
  const singlePiTask = piResults.length === 1 ? text(piResults[0].task) : ''
  const name = gemini?.[1] || text(args.description) || kimiTitle?.[2]
    || (structured.type === 'subagent' ? text(structured.name) : '')
    || (acpEnvelopeArgs ? '' : text(args.name)) || resumedSubagentName(toolCall) || text(progress.name)
    || text(args.subagent_type) || text(args.subagentType) || text(args.agent) || singlePiAgent
    || text(args.Role) || text(args.role) || singleAntigravityRole || antigravityType
    || text(args.agent_preset) || kimiTitle?.[1]
    || (provider === 'hermes' ? /^delegate_task:\s+(.+)$/.exec(title)?.[1] : '')
    || providerLabels[provider][zh ? 0 : 1]
  const metaModelObj = record(rawOutputMeta.model)
  const openCodeMetaModel = provider === 'opencode'
    ? text(rawOutputMeta.model) || [text(metaModelObj.providerID), text(metaModelObj.modelID)].filter(Boolean).join('/')
    : ''
  const rawModel = text(structured.model) || text(progress.model) || text(args.model) || text(args.Model)
    || singlePiModel || openCodeMetaModel
    || (singleAntigravityEntry ? text(singleAntigravityEntry.Model) : '')
  const antigravityWorkspace = provider === 'antigravity' ? text(args.Workspace) || text(args.workspace) : ''
  const dshPreset = provider === 'dsh' ? text(args.agent_preset) : ''
  const dshProvider = provider === 'dsh' ? text(args.provider) : ''
  const model = provider === 'antigravity'
    ? [
      antigravityType && antigravityType !== name ? antigravityType : '',
      rawModel && rawModel !== 'inherit' ? rawModel : '',
      antigravityWorkspace && antigravityWorkspace !== 'inherit' ? antigravityWorkspace : '',
    ].filter(Boolean).join(' · ')
    : provider === 'dsh'
      ? [
        dshPreset && dshPreset !== name ? dshPreset : '',
        dshProvider && rawModel && !rawModel.includes('/') ? `${dshProvider}/${rawModel}` : rawModel,
      ].filter(Boolean).join(' · ')
    : rawModel
  return {
    id: toolRecordId(toolCall),
    provider: provider === 'external' ? text(input.provider) : provider,
    name,
    task: [text(args.prompt) || text(args.message) || text(args.task) || singlePiTask
      || text(args.Prompt) || text(args.brief) || text(args.goal) || text(args.objective) || text(args.query)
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
