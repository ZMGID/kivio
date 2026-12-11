import type { AgentRuntimeConfig } from './externalCliSettings'

export type WebhookFilterOp =
  | 'equals'
  | 'notEquals'
  | 'contains'
  | 'startsWith'
  | 'exists'

export interface WebhookFilter {
  source: string
  op: WebhookFilterOp
  value?: string
}

export type ScheduleRule =
  | { kind: 'webhook'; filters?: WebhookFilter[] }
  | { kind: 'fileWatch'; path: string; patterns?: string[]; debounceSeconds?: number; recursive?: boolean }
  | { kind: 'once'; at: number }
  | { kind: 'interval'; minutes: number; anchorAt?: number | null }
  | { kind: 'daily'; hour: number; minute: number }
  | { kind: 'weekly'; weekdays: number[]; hour: number; minute: number }
  | { kind: 'monthly'; days: number[]; hour: number; minute: number }
  | { kind: 'yearly'; month: number; day: number; hour: number; minute: number }
  | { kind: 'cron'; expr: string }

export type ScheduledTaskTarget =
  // Input only: the conversation is created and bound when the task is saved.
  | { kind: 'newConversation'; agentRuntime?: AgentRuntimeConfig | null; providerId?: string | null; model?: string | null; projectId?: string | null; thinkingLevel?: 'off' | 'low' | 'medium' | 'high' | null }
  | { kind: 'conversation'; conversationId: string }

export interface ScheduledTaskPrecheck {
  command: string
  timeoutSeconds: number
}

export interface ScheduledTaskUsageSummary {
  totalTokens: number
  costUsd: number
  knownRuns: number
  pricedRuns: number
}

export type ScheduledTaskRunStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'failed'
  | 'skipped'
  | 'interrupted'

export type ScheduledTaskSkipKind = 'missed' | 'precheck' | 'filter' | 'duplicateQueued' | 'cancelled' | 'noChange'

export interface ScheduledTaskPrecheckResult {
  command: string
  exitCode: number | null
  timedOut: boolean
  durationMs: number
  stdout: string
  stderr: string
  stdoutTruncated: boolean
  stderrTruncated: boolean
  error: string | null
}

export interface ScheduledTaskRunUsage {
  inputTokens: number | null
  outputTokens: number | null
  totalTokens: number | null
  costUsd: number | null
}

export interface ScheduledTask {
  id: string
  name: string
  prompt: string
  schedule: ScheduleRule
  conversationId: string
  enabled: boolean
  status: 'active' | 'completed'
  nextRunAt: number | null
  lastRunAt: number | null
  lastRunStatus?: ScheduledTaskRunStatus | null
  runCount: number
  lastError: string | null
  missedRunGraceMinutes?: number
  precheck?: ScheduledTaskPrecheck | null
  providerIdOverride?: string | null
  modelOverride?: string | null
  thinkingLevelOverride?: 'off' | 'low' | 'medium' | 'high' | null
  silentOnNoChange?: boolean
  usageSummary?: ScheduledTaskUsageSummary
  source: 'user' | 'chat'
  createdAt: number
  updatedAt: number
  /** Definition counter from the backend. Older payloads omit it; the client does not compare it. */
  revision?: number
}

export interface ScheduledTaskInput {
  id?: string | null
  name: string
  prompt: string
  schedule: ScheduleRule
  target: ScheduledTaskTarget
  enabled?: boolean
  missedRunGraceMinutes?: number | null
  precheck?: ScheduledTaskPrecheck | null
  providerIdOverride?: string | null
  modelOverride?: string | null
  thinkingLevelOverride?: 'off' | 'low' | 'medium' | 'high' | null
  silentOnNoChange?: boolean | null
}

export interface ScheduledTaskRun {
  id: string
  taskId: string
  trigger: 'schedule' | 'manual' | 'webhook' | 'fileWatch'
  scheduledAt: number | null
  status: ScheduledTaskRunStatus
  skipKind?: ScheduledTaskSkipKind | null
  conversationId: string | null
  userMessageId?: string | null
  assistantMessageId?: string | null
  outputSnapshot?: string | null
  outputTruncated?: boolean
  precheckResult?: ScheduledTaskPrecheckResult | null
  usage?: ScheduledTaskRunUsage | null
  occurrenceCount?: number
  lastOccurrenceAt?: number | null
  error: string | null
  createdAt: number
  startedAt: number | null
  finishedAt: number | null
}

export interface ScheduledTaskDashboardRun extends ScheduledTaskRun {
  taskName: string
  taskEnabled: boolean
}

export interface ScheduledTasksRunsDashboardCounts {
  successful24h: number
  failed24h: number
  skipped24h: number
  successful7d: number
  failed7d: number
  skipped7d: number
}

export interface ScheduledTasksRunsDashboard {
  counts: ScheduledTasksRunsDashboardCounts
  runs: ScheduledTaskDashboardRun[]
}

export interface ScheduledTaskWebhookStatus {
  active: boolean
  url: string | null
  method: 'POST'
}

export interface ScheduledTasksChangedEvent {
  taskId: string
  run: ScheduledTaskRun | null
}

/** Tasks plus every queued or running run that still belongs to one of them. Not the saved history. */
export interface ScheduledTasksSnapshot {
  tasks: ScheduledTask[]
  liveRuns: ScheduledTaskRun[]
}
