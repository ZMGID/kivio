import type { BotPeerRequestStatus } from './botContracts'

export const AUTOMATION_SCHEMA_VERSION = 1

export type AutomationNodeType =
  | 'trigger.manual'
  | 'trigger.schedule'
  | 'trigger.hotkey'
  | 'action.bot'
  | 'action.agent'
  | 'action.notify'
  | 'action.http'
  | 'action.set'
  | 'action.clipboard'
  | 'action.file'
  | 'action.command'
  | 'logic.if'
  | 'logic.switch'
  | 'logic.delay'
  | 'agent.runtime'
  | 'agent.context'
  | 'agent.tool'
  | 'agent.skill'

export type ScheduleKind = 'daily' | 'weekdays' | 'interval'

export interface ScheduleData {
  kind: ScheduleKind
  hour: number
  minute: number
  intervalMinutes: number
}

export interface HotkeyData {
  accelerator: string
}

export type AgentRuntimeKind = 'builtin' | 'chat' | 'external' | 'bot'

export type BotNodeMode = 'inline' | 'handoff'

export interface BotNodeData {
  botId: string
  mode?: BotNodeMode
  prompt: string
  subject?: string
  newTopic?: boolean
}

export type AgentSlot = 'runtime' | 'context' | 'tool' | 'skill'

export interface AgentData {
  prompt: string
  /** @deprecated 读时并入 skillIds；写新图请用 skillIds。 */
  skillId?: string | null
  runtimeKind?: AgentRuntimeKind
  botId?: string | null
  externalAgentId?: string | null
  externalModel?: string | null
  providerId?: string | null
  model?: string | null
  /** 非空 = 额外挂载写入/执行类工具；空 = 只挂只读工具 + skill 加载器，不挂记忆。 */
  toolIds?: string[]
  skillIds?: string[]
}

export interface NotifyData {
  body: string
}

export interface HttpData {
  method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE'
  url: string
  headers: string
  body: string
}

export type IfOp = 'contains' | 'equals' | 'notEmpty'

export interface IfData {
  op: IfOp
  value: string
}

export interface SwitchCase {
  id: string
  op: IfOp
  value: string
}

export interface SwitchData {
  cases: SwitchCase[]
}

export const MAX_SWITCH_CASES = 4

export interface SetField {
  key: string
  value: string
}

export interface SetData {
  fields: SetField[]
}

export interface DelayData {
  seconds: number
}

export type ClipboardOp = 'copy' | 'read'

export interface ClipboardData {
  op: ClipboardOp
  text: string
}

export type FileOp = 'read' | 'write'

export interface FileData {
  op: FileOp
  path: string
  content: string
}

export interface CommandData {
  command: string
  cwd?: string
  timeoutSeconds?: number
  continueOnFail?: boolean
}

export type NodeRunStatus = 'running' | 'success' | 'error' | 'skipped'

export interface FlowNodeData {
  label: string
  disabled?: boolean
  schedule?: ScheduleData
  hotkey?: HotkeyData
  bot?: BotNodeData
  agent?: AgentData
  notify?: NotifyData
  http?: HttpData
  if?: IfData
  switch?: SwitchData
  set?: SetData
  delay?: DelayData
  clipboard?: ClipboardData
  file?: FileData
  command?: CommandData
  [key: string]: unknown
}

export interface FlowNode {
  id: string
  type: AutomationNodeType
  position: { x: number; y: number }
  data: FlowNodeData
}

export interface FlowEdge {
  id: string
  source: string
  target: string
  sourceHandle?: string | null
  targetHandle?: string | null
}

export interface Automation {
  schemaVersion: number
  id: string
  name: string
  enabled: boolean
  nodes: FlowNode[]
  edges: FlowEdge[]
  viewport: { x: number; y: number; zoom: number }
  createdAt: string
  updatedAt: string
}

export type AutomationRunStatus = 'running' | 'success' | 'error' | 'cancelled'

export interface AutomationMeta {
  id: string
  name: string
  enabled: boolean
  triggerType: string | null
  triggerDetail?: string | null
  botIds?: string[]
  updatedAt: string
  lastRunStatus?: AutomationRunStatus | string | null
  lastRunAt?: string | null
}

export type AutomationRunOrigin = 'manual' | 'schedule' | 'hotkey' | 'agent'

export interface AutomationChangedEvent {
  kind: string
  id: string
  updatedAt?: string | null
}

export interface AutomationRunEvent {
  kind: 'run_started' | 'node_started' | 'node_finished' | 'run_finished'
  automationId: string
  runId: string
  nodeId?: string | null
  status?: string | null
  output?: string | null
  error?: string | null
}

export interface AutomationRunSummary {
  id: string
  origin: AutomationRunOrigin | string
  status: string
  startedAt: string
  finishedAt?: string | null
  error?: string | null
}

export interface AutomationRunStarted {
  runId: string
}

export interface AutomationRun extends AutomationRunSummary {
  automationId: string
  nodes: Array<{
    nodeId: string
    nodeType: string
    status: string
    input?: NodeOutput | null
    result?: NodeOutput | null
    output?: string | null
    error?: string | null
    handoff?: { requestId: string; status?: BotPeerRequestStatus | null } | null
  }>
}

export interface NodeOutput {
  text: string
  json: unknown
  sources?: Record<string, { text: string; json: unknown }>
}

export interface ValidationIssue {
  nodeId?: string | null
  severity: string
  message: string
}
