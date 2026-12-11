import { type ComponentType, type ReactNode, memo, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { useWorkDisclosure } from './workDisclosure'
import { ChatDisclosureBody } from './ChatDisclosureBody'
import { Button } from '../components/Button'
import { ExternalSubagentEvents, SubagentTimelineEvents } from './SubagentTimelineEvents'
import { McpActionReceipt } from './McpActionReceipt'
import { mcpActionReceipt, type McpActionReceiptData } from './mcpActionReceipts'
import { AlertCircle, Brain, ChevronDown, CircleSlash, ExternalLink, ImageOff, XCircle, type LucideIcon } from 'lucide-react'
import type { AgentTodoItem, AgentTodoState, AgentTodoStatus, ChatMessageSegment, ToolCallRecord, ToolCallStatus } from './types'
import { ExternalSubagentRuntimeContext } from './externalSubagentMember'
import { normalizeToolCallStatus } from './toolStatus'
import { formatToolResultPreview } from './toolResultPreview'
import { hasAskUserStructuredContent, isAskUserToolName } from './askUserTools'
import { antigravitySchedule, canonicalToolName, formatWorkDuration, isAcpToolCall, isExternalChildToolCall, isImageReadToolCall, isNativeTaskToolCall, isNativeWaitToolCall, imageReadCount, imageReadItems, lifecycleSubagentProvider, resolveToolBrand, summarizeToolGroup, toolCallDiffStats, toolDisplayArguments, toolRecordRawName, toolRecordId } from './segments'
import { requestDockDiffPreview, requestDockPreview } from './dock/dockPreview'
import { DiffView } from './dock/DiffView'
import { knowledgeSearchHits, type KbHitView } from './knowledgeBaseHits'
import { webSearchCardView, type WebCitationView } from './webSearchCitations'
import { AskUserBlock } from './AskUserBlock'
import { ChatMarkdown } from './ChatMarkdown'
import { messageFromKivioTool } from './artifactPresentation'
import { kivioMcpInvocation, kivioMcpResultText, kivioMcpWorkLabel, kivioMcpWorkTarget } from './kivioMcpTool'
import {
  formatMcpSubtitle,
  formatMcpToolLabel,
  mcpArgumentEntries,
  parseMcpToolCall,
  summarizeMcpArguments,
  unwrapMcpResultText,
  type McpArgumentEntry,
} from './mcpToolDisplay'
import { CliIcon, KnowledgeIcon, LensIcon, McpIcon, MediaIcon, MemoryIcon, MixerIcon, NotesIcon, ScheduleIcon, SearchNavIcon, SessionsIcon, SkillIcon, TasksIcon, WebSearchIcon } from '../settings/public/icons'
import { ToolAccessIcon, ToolAgentIcon, ToolArtifactsIcon, ToolAskUserIcon, ToolBatchIcon, ToolBrowserIcon, ToolCodeEvalIcon, ToolCopyIcon, ToolDeleteIcon, ToolEditIcon, ToolFetchIcon, ToolFlowIcon, ToolFolderIcon, ToolFolderPlusIcon, ToolGenericIcon, ToolGlobIcon, ToolGoalIcon, ToolHtmlIcon, ToolImageEditIcon, ToolImageGenIcon, ToolMonitorIcon, ToolMoveIcon, ToolNotifyIcon, ToolOutlineIcon, ToolReadIcon, ToolRouteIcon, ToolSaveIcon, ToolSendIcon, ToolStopIcon, ToolSymbolIcon, ToolTeamIcon, ToolTriggerIcon, ToolWorktreeIcon, ToolWriteIcon } from '../components/ToolActionIcons'
import { ToolBrandIcon } from '../components/ToolBrandIcon'
import { api } from '../api/tauri'
import { HistoricalToolResult } from './HistoricalToolResult'
import {
  compactTaskId,
  parseAntigravityCommandOutput,
  sanitizeCommandOutputText,
  type AntigravityCommandResultView,
  type CommandCheckStatus,
} from './antigravityCommandOutput'
import { useLang, useT, type I18n, type Lang } from '../components/i18n'
import { automationHash, setHash } from './chatRoutes'
import { loadAttachmentDataUrl } from './attachmentPreview'
import { openChatImageViewer } from './imageViewer'
import type { ImageReadItem } from './segments'
import { ReasoningPreviewContext } from './reasoningPreview'

export interface ToolCallBlockProps {
  toolCall: ToolCallRecord
  defaultOpen?: boolean
  conversationId?: string | null
  actionReceipt?: McpActionReceiptData | null
}

interface FileMutationFile {
  path: string
  operation: string
  bytesWritten?: number
  bytes_written?: number
  additions: number
  removals: number
  diff?: string
}

interface FileMutationStructuredContent {
  ok?: boolean
  operation: string
  targetTouched?: boolean
  target_touched?: boolean
  resolvedPath?: string | null
  resolved_path?: string | null
  files?: FileMutationFile[]
  bytesWritten?: number
  bytes_written?: number
  additions?: number
  removals?: number
  diff?: string
  warnings?: string[]
  diagnostics?: unknown[]
}

function compactText(text: string, max = 220): string {
  const cleaned = text.replace(/\s+/g, ' ').trim()
  if (cleaned.length <= max) return cleaned
  return `${cleaned.slice(0, max).trimEnd()}...`
}

function previewValue(value: unknown, max = 220): string {
  if (value == null) return ''
  if (typeof value === 'string') return compactText(value, max)
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  try {
    return compactText(JSON.stringify(value, null, 2), max)
  } catch {
    return compactText(String(value), max)
  }
}

function parsedArguments(toolCall: ToolCallRecord): Record<string, unknown> | null {
  return kivioMcpInvocation(toolCall)?.args ?? toolDisplayArguments(toolCall)
}

function isKivioToolDraft(toolCall: ToolCallRecord): boolean {
  const args = parsedArguments(toolCall)
  if (args?._kivioToolDraft === true) return true
  return Boolean(objectValue(objectValue(toolCall.structured_content ?? toolCall.structuredContent)?.toolDraft))
}

/** 展示映射用的规范工具名（别名表在 `canonicalToolName`）。
 *
 *  **只用于 switch 匹配，不要拿它当显示文案**：MCP 工具名（`mcp__server__toolName`）的
 *  大小写有意义，`getToolName` 的 default 分支必须回落 `toolRecordRawName` 的原名。 */
function toolRawName(toolCall: ToolCallRecord): string {
  return canonicalToolName(toolCall)
}

function toolActionName(toolCall: ToolCallRecord): string {
  const name = toolRawName(toolCall)
  if (name !== 'automation' && name !== 'schedule') return name
  if (name === 'schedule' && toolCall.source && toolCall.source !== 'native') return name
  const action = parsedArguments(toolCall)?.action
  return typeof action === 'string'
    ? `${name}_${action}`
    : name
}

/** 文件类工具的目标路径。
 *
 *  claude Code 的内置工具用 `file_path`（NotebookEdit 用 `notebook_path`），Kivio 原生工具
 *  用 `path`。只读 `path` 的话，即便工具名归一化对上了，claude 的 Read/Write/Edit 依然拿不到
 *  目标 —— 名字和字段名是两处**各自独立**的错配。 */
function stripPiAtPrefix(raw: string): string {
  const trimmed = raw.trim()
  return trimmed.startsWith('@') && /[\\/]/.test(trimmed.slice(1)) ? trimmed.slice(1) : trimmed
}

function toolPathArgument(args: Record<string, unknown> | null): string {
  return stripPiAtPrefix(firstString(
    args?.path,
    args?.file_path,
    args?.filePath,
    args?.notebook_path,
    args?.notebookPath,
    args?.relative_path,
    args?.relativePath,
    args?.target_file,
    args?.TargetFile,
    args?.AbsolutePath,
    args?.DirectoryPath,
    args?.dir_path,
    args?.directory,
  ))
}

type ToolGlyphComponent = LucideIcon | ComponentType<{ size?: number; strokeWidth?: number; className?: string; 'data-tool-icon'?: string }>

interface ResolvedToolGlyph {
  Icon: ToolGlyphComponent
  iconId?: string
}

function onDemandToolUri(toolCall: ToolCallRecord): string | null {
  const path = toolPathArgument(parsedArguments(toolCall)).trim()
  return path.startsWith('tool://') ? path.slice('tool://'.length).trim() : null
}

function isDirectoryReadToolCall(toolCall: ToolCallRecord): boolean {
  if (onDemandToolUri(toolCall) !== null) return false
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (Array.isArray(structured?.entries)) return true
  const rawResult = toolCall.result_preview ?? toolCall.resultPreview ?? toolCall.result ?? toolCall.output
  if (typeof rawResult === 'string') {
    if (/^\s*\{[\s\S]{0,240}"entries"\s*:\s*\[/.test(rawResult)) return true
    if (/<type>\s*directory\s*<\/type>/i.test(rawResult) && /<entries>/i.test(rawResult)) return true
  } else if (Array.isArray(objectValue(rawResult)?.entries)) {
    return true
  }
  const path = toolPathArgument(parsedArguments(toolCall))
  return Boolean(path && /[\\/]$/.test(path.trim()))
}

function toolGlyph(toolCall: ToolCallRecord): ResolvedToolGlyph | undefined {
  if (antigravitySchedule(toolCall)) return { Icon: ScheduleIcon, iconId: 'schedule' }
  const raw = toolRawName(toolCall)
  switch (raw) {
    case 'read':
    case 'read_file':
      if (onDemandToolUri(toolCall) !== null) return { Icon: SearchNavIcon, iconId: 'search' }
      return isDirectoryReadToolCall(toolCall) ? { Icon: ToolFolderIcon } : { Icon: ToolReadIcon }
    case 'image_view':
      return { Icon: LensIcon, iconId: 'lens' }
    case 'view_file_outline':
      return { Icon: ToolOutlineIcon }
    case 'view_code_item':
    case 'lsp':
      return { Icon: ToolSymbolIcon }
    case 'edit':
    case 'edit_file':
      return { Icon: ToolEditIcon }
    case 'write':
    case 'write_file':
      if (onDemandToolUri(toolCall) !== null) return { Icon: ToolRouteIcon }
      return { Icon: ToolWriteIcon }
    case 'bash':
    case 'run_command':
    case 'bash_output':
    case 'task_output':
    case 'write_stdin':
    case 'command_status':
    case 'send_command_input':
    case 'manage_task':
      return { Icon: CliIcon, iconId: 'terminal' }
    case 'kill_background':
    case 'kill_task':
      return { Icon: ToolStopIcon }
    case 'monitor':
      return { Icon: ToolMonitorIcon }
    case 'eval':
      return { Icon: ToolCodeEvalIcon }
    case 'grep':
    case 'search_files':
    case 'code_search':
    case 'tool_search':
    case 'web_find_in_page':
    case 'session_search':
    case 'search_marketplace':
      return { Icon: SearchNavIcon, iconId: 'search' }
    case 'batch':
      return { Icon: ToolBatchIcon }
    case 'tool_call':
      return { Icon: ToolRouteIcon }
    case 'find':
    case 'glob':
    case 'glob_files':
      return { Icon: ToolGlobIcon }
    case 'ls':
    case 'list_dir':
      return { Icon: ToolFolderIcon }
    case 'delete':
      return { Icon: ToolDeleteIcon }
    case 'move':
      return { Icon: ToolMoveIcon }
    case 'copy':
      return { Icon: ToolCopyIcon }
    case 'create_dir':
      return { Icon: ToolFolderPlusIcon }
    case 'stat':
    case 'stat_path':
      return { Icon: ToolGlobIcon }
    case 'web_search':
    case 'search_web':
    case 'google_web_search':
      return { Icon: WebSearchIcon, iconId: 'web-search' }
    case 'web_fetch':
      return { Icon: ToolFetchIcon }
    case 'browser_subagent':
      return { Icon: ToolBrowserIcon }
    case 'knowledge_search':
      return { Icon: KnowledgeIcon, iconId: 'knowledge' }
    case 'advisor':
      return { Icon: SessionsIcon, iconId: 'advisor' }
    case 'html_render':
    case 'html_preview':
      return { Icon: ToolHtmlIcon }
    case 'present_artifacts':
      return { Icon: ToolArtifactsIcon }
    case 'kivio_inspect':
      return { Icon: LensIcon, iconId: 'lens' }
    case 'kivio_configure':
      return { Icon: MixerIcon, iconId: 'configure' }
    case 'skill':
    case 'skill_activate':
    case 'skill_view':
    case 'skill_manage':
    case 'skills_list':
      return { Icon: SkillIcon, iconId: 'skill' }
    case 'todo_write':
    case 'todo_read':
    case 'todo_update':
    case 'taskcreate':
    case 'taskupdate':
    case 'tasklist':
    case 'task_get':
      return { Icon: TasksIcon, iconId: 'tasks' }
    case 'save_plan':
    case 'enter_plan_mode':
    case 'exit_plan_mode':
      return { Icon: NotesIcon, iconId: 'plan' }
    case 'initialize_goal_criteria':
    case 'report_goal_progress':
    case 'goal_complete':
    case 'goal_blocked':
    case 'goal_wait':
    case 'create_goal':
    case 'get_goal':
    case 'update_goal':
    case 'update_focus':
    case 'update_topic':
      return { Icon: ToolGoalIcon }
    case 'yield':
    case 'send_message':
    case 'post_message':
      return { Icon: ToolSendIcon }
    case 'read_board':
      return { Icon: ToolReadIcon }
    case 'swarm_wait':
      return { Icon: ScheduleIcon }
    case 'memory':
    case 'memory_read':
    case 'memory_search':
    case 'memory_modify':
      return { Icon: MemoryIcon, iconId: 'memory' }
    case 'think':
      return { Icon: Brain, iconId: 'think' }
    case 'save_assistant':
      return { Icon: ToolSaveIcon }
    case 'mixer_vision':
      return { Icon: LensIcon, iconId: 'lens' }
    case 'mixer_video_analysis':
    case 'video_gen':
      return { Icon: MediaIcon, iconId: 'video' }
    case 'mixer_generate_image':
    case 'image_generation':
      return { Icon: ToolImageGenIcon }
    case 'image_edit':
      return { Icon: ToolImageEditIcon }
    case 'agent':
    case 'task':
    case 'wait':
    case 'define_subagent':
    case 'manage_subagents':
    case 'swarm':
    case 'list_subagent_models':
      return { Icon: ToolAgentIcon }
    case 'team_create':
    case 'team_delete':
      return { Icon: ToolTeamIcon }
    case 'enter_worktree':
    case 'exit_worktree':
      return { Icon: ToolWorktreeIcon }
    case 'list_mcp_resources':
    case 'read_mcp_resource':
    case 'list_plugin_accounts':
      return { Icon: McpIcon, iconId: 'mcp' }
    case 'request_access':
    case 'get_access':
      return { Icon: ToolAccessIcon }
    case 'remote_trigger':
      return { Icon: ToolTriggerIcon }
    case 'push_notification':
      return { Icon: ToolNotifyIcon }
    case 'ask_user':
      return { Icon: ToolAskUserIcon }
    case 'automation':
    case 'automation_run':
    case 'automation_list':
    case 'automation_get':
    case 'automation_upsert':
    case 'automation_set_enabled':
    case 'automation_runs':
    case 'automation_delete':
    case 'run_workflow':
      return { Icon: ToolFlowIcon }
    case 'schedule':
    case 'schedule_create':
    case 'schedule_list':
    case 'schedule_update':
    case 'schedule_delete':
    case 'schedule_view':
    case 'cron_create':
    case 'cron_delete':
    case 'cron_list':
    case 'schedule_wakeup':
    case 'sleep':
    case 'clock':
    case 'wait_tasks':
      return { Icon: ScheduleIcon, iconId: 'schedule' }
  }
  if (structuredTodoState(toolCall)) return { Icon: TasksIcon, iconId: 'tasks' }
}

function isKivioServerToolName(name: unknown): boolean {
  return typeof name === 'string' && /^(?:mcp__)?(?:kivio-server|kivio)(?:__|[./])/.test(name.toLowerCase())
}

function isKivioServerToolCall(toolCall: ToolCallRecord): boolean {
  if (kivioMcpInvocation(toolCall)
    || /^(?:kivio-server|kivio)$/i.test(toolCall.server_name || toolCall.serverName || '')
    || isKivioServerToolName(toolRecordRawName(toolCall))) return true
  const input = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (toolCall.source !== 'external_cli'
    || (input?.sessionUpdate !== 'tool_call' && input?.sessionUpdate !== 'tool_call_update')) return false
  if (isKivioServerToolName(input.name) || isKivioServerToolName(input.toolName)) return true
  const calls = objectValue(objectValue(input.rawOutput)?.metadata)?.toolCalls
  return Array.isArray(calls) && calls.length > 0 && calls.every(call => isKivioServerToolName(objectValue(call)?.tool))
}

function isAskUserTool(toolCall: ToolCallRecord): boolean {
  return hasAskUserStructuredContent(toolCall.structured_content ?? toolCall.structuredContent)
    || isAskUserToolName(toolRecordRawName(toolCall))
}

function objectValue(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null
}

function todoStatusLabel(t: I18n, status?: string): string {
  switch (status) {
    case 'completed':
      return t.agentTodoStatusDone
    case 'in_progress':
      return t.agentTodoStatusNow
    case 'pending':
      return t.agentTodoStatusNext
    case 'cancelled':
      return t.agentTodoStatusSkipped
    default:
      return status ? compactText(status, 24) : ''
  }
}

function normalizeTodoItem(value: unknown): AgentTodoItem | null {
  const item = objectValue(value)
  if (!item) return null
  const id = typeof item.id === 'string' ? item.id.trim() : ''
  const content = typeof item.content === 'string'
    ? item.content.trim()
    : typeof item.title === 'string'
      ? item.title.trim()
      : ''
  const rawStatus = typeof item.status === 'string' ? item.status : ''
  if (!id && !content) return null
  const status: AgentTodoStatus =
    rawStatus === 'completed' || rawStatus === 'done'
      ? 'completed'
      : rawStatus === 'in_progress'
        ? 'in_progress'
        : rawStatus === 'cancelled' || rawStatus === 'canceled' || rawStatus === 'skipped' || rawStatus === 'failed'
          ? 'cancelled'
          : 'pending'
  return {
    // dsh 的 todo_write 没有 id，官方用 content 当身份。
    id: id || content,
    content,
    status,
  }
}

function normalizeTodoItems(value: unknown): AgentTodoItem[] {
  if (!Array.isArray(value)) return []
  return value
    .map((item) => normalizeTodoItem(item))
    .filter((item): item is AgentTodoItem => Boolean(item))
}

function todoCounts(items?: AgentTodoItem[]): { completed: number; total: number } | null {
  if (!items?.length) return null
  return {
    completed: items.filter((item) => item.status === 'completed').length,
    // 取消的条目不计入分母，与输入框上方的 Todo 条一致。
    total: items.filter((item) => item.status !== 'cancelled').length,
  }
}

// 函数式替换：值里的 `$&` / `$'` / `$$` 等（shell、正则里很常见）原样显示，不当替换模式解析。
function fill(template: string, key: string, value: string | number): string {
  return template.replace(`{${key}}`, () => String(value))
}

function countLabel(n: number, one: string, many: string): string {
  return n === 1 ? one : fill(many, 'n', n)
}

function formatTodoCounts(items?: AgentTodoItem[]): string {
  const counts = todoCounts(items)
  return counts ? `${counts.completed}/${counts.total}` : ''
}

function structuredTodoState(toolCall: ToolCallRecord): AgentTodoState | null {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const todoState = objectValue(structured?.todoState)
  if (!todoState) return null
  return {
    items: normalizeTodoItems(todoState.items),
    updated_at: typeof todoState.updated_at === 'number' ? todoState.updated_at : undefined,
    updatedAt: typeof todoState.updatedAt === 'number' ? todoState.updatedAt : undefined,
  }
}

/** 内置 todo_write 在全部完成/取消时清空清单，结构化结果里带 `cleared: true`。 */
function structuredTodoCleared(toolCall: ToolCallRecord): boolean {
  return objectValue(toolCall.structured_content ?? toolCall.structuredContent)?.cleared === true
}

function stringArrayValue(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  return value.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
}

function stringValue(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function runningPartialOutput(toolCall: ToolCallRecord): string {
  if (normalizeToolCallStatus(toolCall.status) !== 'running') return ''
  if (toolCall.source !== 'external_cli' && toolCall.source !== 'mcp') return ''
  return toolCall.result_preview ?? toolCall.resultPreview ?? ''
}

function StreamingToolOutput({ output }: { output: string }) {
  const ref = useRef<HTMLPreElement>(null)
  const cleaned = useMemo(() => sanitizeCommandOutputText(output), [output])
  useLayoutEffect(() => {
    if (ref.current) ref.current.scrollTop = ref.current.scrollHeight
  }, [cleaned])
  return (
    <pre ref={ref} tabIndex={0} className="custom-scrollbar max-h-40 overflow-x-hidden overflow-y-auto whitespace-pre-wrap break-words font-mono text-[11px] leading-[1.5] text-neutral-500">
      {cleaned}
    </pre>
  )
}

const COMMAND_CHECK_TONE: Record<CommandCheckStatus, string> = {
  passed: 'text-success',
  failed: 'text-danger',
  pending: 'text-warning',
  skipped: 'text-muted-foreground',
}

function commandCheckLabel(t: I18n, status: CommandCheckStatus): string {
  switch (status) {
    case 'passed': return t.prChecksSuccess
    case 'failed': return t.prChecksFailure
    case 'pending': return t.prChecksPending
    case 'skipped': return t.prChecksSkipped
  }
}

function AntigravityCommandResult({ view }: { view: AntigravityCommandResultView }) {
  const t = useT()
  const hasMeta = Boolean(
    view.backgroundTask
    || view.exitCode !== undefined
    || view.duration
    || view.truncated
    || view.earlierTruncated
    || view.outputFilePath
    || view.imagePath,
  )
  const exitTone = view.exitCode === undefined
    ? ''
    : view.exitCode === 0
      ? 'text-muted-foreground'
      : 'text-danger font-medium'
  return (
    <div className="min-w-0 space-y-1.5">
      {view.cwd && (
        <div className="truncate font-mono text-[11px] text-muted-foreground" title={view.cwd}>
          {view.cwd}
        </div>
      )}
      {hasMeta && (
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[11px] text-muted-foreground">
          {view.backgroundTask && (
            <span className="font-mono text-foreground/80" title={view.backgroundTask.fullTaskId}>
              {t.toolCardBackgroundTask} · {view.backgroundTask.taskId}
            </span>
          )}
          {view.exitCode !== undefined && (
            <span className={`tabular-nums ${exitTone}`}>
              {fill(t.toolCardExitCode, 'n', view.exitCode)}
            </span>
          )}
          {view.duration && <span className="tabular-nums">{view.duration}</span>}
          {view.earlierTruncated && <span>{t.toolCardEarlierTruncated}</span>}
          {view.truncated && <span>{t.toolCardOutputTruncated}</span>}
          {view.outputFilePath && (
            <Button
              variant="ghost"
              size="sm"
              title={view.outputFilePath}
              onClick={() => requestDockPreview(view.outputFilePath!)}
            >
              {view.backgroundTask ? t.toolCardOpenTaskLog : t.toolCardOpenFullOutput}
            </Button>
          )}
          {view.imagePath && (
            <Button
              variant="ghost"
              size="sm"
              title={view.imagePath}
              onClick={() => requestDockPreview(view.imagePath!)}
            >
              {t.toolCardOpenOutputImage}
            </Button>
          )}
        </div>
      )}
      {view.checks && view.checks.length > 0 && (
        <ul className="min-w-0 divide-y divide-border rounded-md border border-border/70 px-2">
          {view.checks.map((item, index) => (
            <li key={`${item.name}-${index}`} className="flex min-w-0 items-baseline gap-2 py-1 text-[11px]">
              <span className="min-w-0 flex-1 break-words text-foreground">{item.name}</span>
              {item.detail && (
                <span className="min-w-0 max-w-[40%] truncate font-mono text-muted-foreground" title={item.detail}>
                  {item.detail}
                </span>
              )}
              <span className={`shrink-0 ${COMMAND_CHECK_TONE[item.status]}`}>
                {commandCheckLabel(t, item.status)}
              </span>
            </li>
          ))}
        </ul>
      )}
      {view.output && (
        <pre
          tabIndex={0}
          className="custom-scrollbar max-h-56 overflow-auto rounded-md bg-muted px-2 py-1.5 font-mono text-[11px] leading-[1.55] whitespace-pre text-foreground/85"
        >
          {view.output}
        </pre>
      )}
    </div>
  )
}

function numberValue(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0
}

interface AdvisorView {
  model?: string
  question?: string
  advice?: string
}

/** Parse the advisor tool's structured content ({type:"advisor", model,
 *  question, advice}). Returns null for non-advisor records. */
function structuredAdvisor(toolCall: ToolCallRecord): AdvisorView | null {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (!structured || structured.type !== 'advisor') return null
  return {
    model: stringValue(structured.model) || undefined,
    question: stringValue(structured.question) || undefined,
    advice: stringValue(structured.advice) || undefined,
  }
}

interface AutomationRunNodeView {
  nodeId: string
  nodeType: string
  status: string
  output?: string
  error?: string
}

function structuredAutomationRun(toolCall: ToolCallRecord): {
  automationId: string
  runId: string
  name: string
  status?: string
  nodes: AutomationRunNodeView[]
} | null {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (!structured || structured.type !== 'automation_run') return null
  const nodes = Array.isArray(structured.nodes)
    ? structured.nodes.flatMap((item) => {
        const node = objectValue(item)
        if (!node) return []
        const nodeId = stringValue(node.nodeId ?? node.node_id)
        if (!nodeId) return []
        return [{
          nodeId,
          nodeType: stringValue(node.nodeType ?? node.node_type),
          status: stringValue(node.status) || 'running',
          output: stringValue(node.output) || undefined,
          error: stringValue(node.error) || undefined,
        }]
      })
    : []
  return {
    automationId: stringValue(structured.automationId ?? structured.automation_id),
    runId: stringValue(structured.runId ?? structured.run_id),
    name: stringValue(structured.name),
    status: stringValue(structured.status) || undefined,
    nodes,
  }
}

function isAutomationRunRecord(toolCall: ToolCallRecord): boolean {
  if (structuredAutomationRun(toolCall)) return true
  return toolActionName(toolCall) === 'automation_run'
}

function AutomationRunBlock({ toolCall, defaultOpen }: ToolCallBlockProps) {
  const t = useT()
  const status = normalizeToolCallStatus(toolCall.status)
  const view = useMemo(() => structuredAutomationRun(toolCall), [toolCall])
  const args = useMemo(() => parsedArguments(toolCall), [toolCall])
  const automationId = view?.automationId || stringValue(args?.id)
  const name = view?.name || stringValue(args?.name)
  const [liveNodes, setLiveNodes] = useState<AutomationRunNodeView[]>(view?.nodes ?? [])
  const [liveStep, setLiveStep] = useState('')

  useEffect(() => {
    if (view?.nodes?.length) setLiveNodes(view.nodes)
  }, [view])

  useEffect(() => {
    if (!automationId) return
    const pinnedRunId = view?.runId ?? ''
    const followLive = status === 'running' || Boolean(pinnedRunId)
    if (!followLive) return
    let cancelled = false
    let lockedId = pinnedRunId
    let unlisten: (() => void) | undefined
    void api.onAutomationRun((event) => {
      if (event.automationId !== automationId) return
      if (lockedId && event.runId !== lockedId) return
      if (!lockedId && event.runId) lockedId = event.runId
      if (event.kind === 'node_started' && event.nodeId) {
        setLiveStep(event.nodeId)
        setLiveNodes((current) => upsertLiveNode(current, event.nodeId!, 'running'))
      }
      if (event.kind === 'node_finished' && event.nodeId) {
        setLiveNodes((current) => upsertLiveNode(
          current,
          event.nodeId!,
          event.status || 'success',
          event.output,
          event.error,
        ))
      }
      if (event.kind === 'run_finished') {
        setLiveStep('')
      }
    }).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    }).catch(() => {})
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [automationId, view?.runId, status])

  const nodes = liveNodes.length ? liveNodes : (view?.nodes ?? [])
  const current = nodes.find((node) => node.status === 'running')
  const runningLabel = current
    ? `${t.chatAutomationExecuting}: ${current.nodeType || current.nodeId}`
    : liveStep
      ? `${t.chatAutomationExecuting}: ${liveStep}`
      : `${t.chatAutomationStatusRunning}…`
  const statusLine = status === 'running'
    ? runningLabel
    : status === 'error'
      ? (toolCall.error ? compactToolError(toolCall.error) : t.chatAutomationStatusError)
      : status === 'cancelled'
        ? t.chatAutomationCancelled
        : ''
  const target = [name || automationId, statusLine].filter(Boolean).join(' · ')

  return (
    <DefaultToolCallBlock
      toolCall={toolCall}
      defaultOpen={defaultOpen ?? (status === 'running' || nodes.length > 0)}
      target={target}
      extraDetails={(nodes.length > 0 || automationId) ? (
        <>
          {nodes.length > 0 && (
            <div className="space-y-0.5 font-mono text-[11px] text-neutral-500">
              {nodes.map((node) => (
                <div key={node.nodeId} className="flex min-w-0 items-center gap-1.5">
                  <span className="shrink-0">
                    {node.status === 'success' ? '✓' : node.status === 'error' ? '✗' : node.status === 'running' ? '…' : '·'}
                  </span>
                  <span className="min-w-0 truncate">{node.nodeType || node.nodeId}</span>
                </div>
              ))}
            </div>
          )}
          {automationId && (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setHash(automationHash(automationId))}
            >
              {t.chatAutomationOpenWorkflow}
            </Button>
          )}
        </>
      ) : undefined}
    />
  )
}

function upsertLiveNode(
  nodes: AutomationRunNodeView[],
  nodeId: string,
  status: string,
  output?: string | null,
  error?: string | null,
): AutomationRunNodeView[] {
  const next = nodes.map((node) => (
    node.nodeId === nodeId
      ? {
          ...node,
          status,
          output: output ?? node.output,
          error: error ?? node.error,
        }
      : node
  ))
  if (next.some((node) => node.nodeId === nodeId)) return next
  return [...next, { nodeId, nodeType: nodeId, status, output: output ?? undefined, error: error ?? undefined }]
}

function normalizeFileMutationFile(value: unknown): FileMutationFile | null {
  const file = objectValue(value)
  if (!file) return null
  const path = firstString(file.path, file.filePath, file.relativePath, file.movePath).trim()
  if (!path) return null
  const kindObj = objectValue(file.kind)
  const operation = firstString(file.operation, file.type, typeof file.kind === 'string' ? file.kind : kindObj?.type) || 'edit'
  const diff = firstString(file.diff, file.patch)
  return {
    path,
    operation,
    bytesWritten: numberValue(file.bytesWritten),
    bytes_written: numberValue(file.bytes_written),
    additions: numberValue(file.additions),
    removals: numberValue(file.removals),
    diff,
  }
}

function countDiffPlusMinus(diff: string): { additions: number; removals: number } {
  let additions = 0
  let removals = 0
  for (const line of diff.split('\n')) {
    if (line.startsWith('+++') || line.startsWith('---')) continue
    if (line.startsWith('+')) additions += 1
    else if (line.startsWith('-')) removals += 1
  }
  return { additions, removals }
}

function acpDiffBlocksToPatch(blocks: unknown[]): { diff: string; files: FileMutationFile[] } {
  const chunks: string[] = []
  const files: FileMutationFile[] = []
  for (const item of blocks) {
    const block = objectValue(item)
    if (!block || (block.type && block.type !== 'diff')) continue
    const path = firstString(block.path, block.filePath).trim()
    const explicitPatch = firstString(block.patch, block.diff)
    let blockDiff = explicitPatch
    if (!blockDiff) {
      const oldText = stringValue(block.oldText ?? block.old_text)
      const newText = stringValue(block.newText ?? block.new_text)
      if (oldText || newText) {
        const cleanPath = path.replace(/\\/g, '/')
        const header = cleanPath
          ? `diff --git a/${cleanPath} b/${cleanPath}\n--- a/${cleanPath}\n+++ b/${cleanPath}\n@@ @@\n`
          : '@@ @@\n'
        const removed = oldText ? oldText.split('\n').map((line) => `-${line}`).join('\n') : ''
        const added = newText ? newText.split('\n').map((line) => `+${line}`).join('\n') : ''
        blockDiff = `${header}${[removed, added].filter(Boolean).join('\n')}`
      }
    } else if (path && !blockDiff.includes('diff --git ')) {
      const cleanPath = path.replace(/\\/g, '/')
      blockDiff = `diff --git a/${cleanPath} b/${cleanPath}\n${blockDiff}`
    }
    if (blockDiff) {
      chunks.push(blockDiff)
      if (path) {
        const counts = countDiffPlusMinus(blockDiff)
        files.push({
          path,
          operation: 'edit',
          additions: counts.additions,
          removals: counts.removals,
          diff: blockDiff,
        })
      }
    }
  }
  return { diff: chunks.join('\n'), files }
}

// `write`/`edit` are the current Pi-style names. `write_file`/`edit_file` are
// legacy aliases from before the Pi-style rename: persisted conversations still
// carry their ToolCallRecords and must keep rendering.
function isFileMutationTool(rawName: string): boolean {
  return ['write', 'edit', 'write_file', 'edit_file'].includes(rawName)
}

function KnowledgeHits({ hits }: { hits: KbHitView[] }) {
  return (
    <div className="space-y-1.5">
      {hits.map((hit, idx) => (
        <div
          key={`${hit.n}-${idx}`}
          className="rounded-md border border-neutral-900/[0.08] bg-neutral-900/[0.02] p-2"
        >
          <div className="flex items-center gap-1.5 text-[11px] font-medium text-neutral-500">
            <span className="shrink-0 rounded bg-[var(--accent)]/15 px-1 text-accent">[{hit.n}]</span>
            <span className="min-w-0 truncate">
              {hit.docName}
              {hit.headingPath ? ` · ${hit.headingPath}` : ''}
            </span>
            <span className="ml-auto shrink-0 tabular-nums text-neutral-400 dark:text-neutral-500">
              {hit.score.toFixed(2)}
            </span>
          </div>
          <div className="mt-1 line-clamp-4 whitespace-pre-wrap break-words text-neutral-500">
            {hit.text}
          </div>
        </div>
      ))}
    </div>
  )
}

/** 联网搜索来源目录：编号 + 可点标题（浏览器打开）+ 域名/日期 + 摘要。
 *  行样式对齐 Lens 的 WebSearchBlock，编号与答案正文 `[n]` 角标一致。 */
function WebSources({ citations }: { citations: WebCitationView[] }) {
  return (
    <div className="space-y-0.5">
      {citations.map((citation) => (
        <button
          key={`${citation.n}-${citation.url}`}
          type="button"
          onClick={() => {
            void api.openExternal(citation.url).catch((err) => console.error('openExternal failed', err))
          }}
          className="group block w-full min-w-0 rounded-md px-1.5 py-1 text-left transition-colors hover:bg-neutral-900/[0.03]"
          title={citation.url}
        >
          <div className="flex items-center gap-1.5 min-w-0">
            <span className="shrink-0 w-4 text-[11px] font-medium tabular-nums text-accent">
              [{citation.n}]
            </span>
            <span className="min-w-0 flex-1 truncate text-[12px] font-medium text-neutral-700 decoration-1 underline-offset-[3px] transition-colors group-hover:text-[var(--accent)] group-hover:underline">
              {citation.title}
            </span>
            <ExternalLink
              size={10.5}
              className="shrink-0 text-neutral-400 transition-colors group-hover:text-[var(--accent)] dark:text-neutral-500"
            />
          </div>
          <div className="mt-0.5 truncate pl-5 text-[11px] leading-4 text-neutral-400 dark:text-neutral-500">
            {citation.host}
            {citation.publishedDate ? ` · ${citation.publishedDate}` : ''}
          </div>
          {citation.snippet && (
            <div className="mt-0.5 line-clamp-3 pl-5 whitespace-pre-wrap break-words text-[11px] leading-5 text-neutral-500">
              {citation.snippet}
            </div>
          )}
        </button>
      ))}
    </div>
  )
}

function structuredFileMutation(toolCall: ToolCallRecord): FileMutationStructuredContent | null {
  const rawName = toolRawName(toolCall)
  if (!isFileMutationTool(rawName)) return null

  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured && objectValue(structured.toolDraft)) return null

  const rawOutput = objectValue(structured?.rawOutput)
  const rawMeta = objectValue(rawOutput?.metadata)
  const args = parsedArguments(toolCall)
  const rawChanges = !structured && Array.isArray(args?.changes) ? args.changes : null

  const diffBlocks = Array.isArray(structured?.diffBlocks)
    ? structured.diffBlocks
    : Array.isArray(structured?.content)
      ? structured.content.filter((item) => objectValue(item)?.type === 'diff')
      : []
  const acpDiff = diffBlocks.length > 0 ? acpDiffBlocksToPatch(diffBlocks) : null

  const rawFileSource = Array.isArray(structured?.files)
    ? structured.files
    : Array.isArray(rawMeta?.files)
      ? rawMeta.files
      : rawChanges ?? []
  const normalizedFiles = rawFileSource
    .map((file) => normalizeFileMutationFile(file))
    .filter((file): file is FileMutationFile => Boolean(file))
  const files = normalizedFiles.length > 0 ? normalizedFiles : (acpDiff?.files ?? [])

  const diff = firstString(
    structured?.diff,
    structured?.patch,
    rawMeta?.diff,
    rawMeta?.patch,
    acpDiff?.diff,
  )
  const resolvedPath = firstString(
    structured?.resolvedPath,
    structured?.resolved_path,
  ) || null

  const hasMutationShape = Boolean(
    typeof structured?.ok === 'boolean' ||
    typeof structured?.operation === 'string' ||
    typeof structured?.targetTouched === 'boolean' ||
    typeof structured?.target_touched === 'boolean' ||
    resolvedPath ||
    files.length > 0 ||
    Boolean(diff) ||
    typeof structured?.additions === 'number' ||
    typeof structured?.removals === 'number' ||
    Array.isArray(structured?.warnings) ||
    Array.isArray(structured?.diagnostics),
  )
  if (!hasMutationShape) return null

  const effectiveResolvedPath = resolvedPath
    || firstString(structured?.filePath, structured?.file_path)
    || null

  const operation = typeof structured?.operation === 'string' ? structured.operation : rawName
  const hasExplicitCounts = typeof structured?.additions === 'number' || typeof structured?.removals === 'number'
  let additions = numberValue(structured?.additions)
  let removals = numberValue(structured?.removals)
  if (!hasExplicitCounts) {
    if (diff) {
      const counts = countDiffPlusMinus(diff)
      additions = counts.additions
      removals = counts.removals
    } else if (files.some((file) => (file.additions ?? 0) > 0 || (file.removals ?? 0) > 0)) {
      additions = files.reduce((sum, file) => sum + (file.additions ?? 0), 0)
      removals = files.reduce((sum, file) => sum + (file.removals ?? 0), 0)
    }
  }

  return {
    ok: typeof structured?.ok === 'boolean'
      ? structured.ok
      : normalizeToolCallStatus(toolCall.status) !== 'error',
    operation,
    targetTouched: typeof structured?.targetTouched === 'boolean' ? structured.targetTouched : undefined,
    target_touched: typeof structured?.target_touched === 'boolean' ? structured.target_touched : undefined,
    resolvedPath: effectiveResolvedPath,
    resolved_path: effectiveResolvedPath,
    files,
    bytesWritten: numberValue(structured?.bytesWritten),
    bytes_written: numberValue(structured?.bytes_written),
    additions,
    removals,
    diff,
    warnings: stringArrayValue(structured?.warnings),
    diagnostics: Array.isArray(structured?.diagnostics) ? structured.diagnostics : [],
  }
}

function fileMutationStats(mutation: FileMutationStructuredContent): string {
  return `+${mutation.additions ?? 0} -${mutation.removals ?? 0}`
}

/** 完整 diff 文本（单文件 diff 或逐文件拼接），显示前洗掉 Windows `\\?\` 前缀。 */
function mutationDiffText(mutation: FileMutationStructuredContent): string {
  return (mutation.diff || (mutation.files ?? []).map((file) => file.diff).filter(Boolean).join('\n'))
    .replace(/\\\\\?\\/g, '')
    .trim()
}

/** Windows canonicalize 会给绝对路径加 `\\?\` 前缀（后端结果原样带出），显示前洗掉。 */
function cleanWinPath(path: string): string {
  return path.replace(/^(\\\\\?\\|\/\/\?\/)/, '')
}

function fileMutationTarget(t: I18n, mutation: FileMutationStructuredContent): string {
  if (mutation.files?.length === 1) return cleanWinPath(mutation.files[0]?.path || '')
  if (mutation.files?.length) return fill(t.toolCardFileCount, 'n', mutation.files.length)
  return cleanWinPath(mutation.resolvedPath || mutation.resolved_path || '')
}

function fileMutationPreview(t: I18n, mutation: FileMutationStructuredContent): string {
  const target = fileMutationTarget(t, mutation)
  const stats = mutation.files?.length ? fileMutationStats(mutation) : ''
  return [target, stats].filter(Boolean).join(' · ')
}

/** 从参数里抽出 Edit/Write 的新旧文本对（外部 CLI 的记录没有后端 structured 统计时用）。 */
function argEditPairs(rawName: string, args: Record<string, unknown> | null): Array<{ old: string; new: string }> {
  if (rawName === 'write' || rawName === 'write_file') {
    const content = stringValue(args?.content) || stringValue(args?.text) || stringValue(args?.CodeContent)
    return content ? [{ old: '', new: content }] : []
  }
  const edits = Array.isArray(args?.edits) ? args.edits : null
  if (edits) {
    return edits
      .map((edit) => objectValue(edit))
      .filter((edit): edit is Record<string, unknown> => Boolean(edit))
      .map((edit) => ({
        old: stringValue(edit.old_string) || stringValue(edit.oldString) || stringValue(edit.oldText) || stringValue(edit.old_text),
        new: stringValue(edit.new_string) || stringValue(edit.newString) || stringValue(edit.newText) || stringValue(edit.new_text),
      }))
      .filter((pair) => pair.old || pair.new)
  }
  const chunks = Array.isArray(args?.ReplacementChunks) ? args.ReplacementChunks : null
  if (chunks) {
    return chunks
      .map((chunk) => objectValue(chunk))
      .filter((chunk): chunk is Record<string, unknown> => Boolean(chunk))
      .map((chunk) => ({ old: stringValue(chunk.TargetContent), new: stringValue(chunk.ReplacementContent) }))
      .filter((pair) => pair.old || pair.new)
  }
  const oldString = stringValue(args?.old_string)
    || stringValue(args?.oldString)
    || stringValue(args?.oldText)
    || stringValue(args?.old_str)
    || stringValue(args?.TargetContent)
  const newString = stringValue(args?.new_string)
    || stringValue(args?.newString)
    || stringValue(args?.newText)
    || stringValue(args?.new_str)
    || stringValue(args?.ReplacementContent)
    || stringValue(args?.new_source)
  return oldString || newString ? [{ old: oldString, new: newString }] : []
}

/** 折叠行的 `+N -N`：优先用后端 structured_content 的真实统计；没有（外部 CLI 的
 *  Edit/Write）就走 `toolCallDiffStats` 按参数行数估算，只在调用成功后显示。 */
function fileMutationInlineStats(
  toolCall: ToolCallRecord,
  mutation: FileMutationStructuredContent | null,
): { additions: number; removals: number } | null {
  if (mutation) return { additions: mutation.additions ?? 0, removals: mutation.removals ?? 0 }
  return toolCallDiffStats(toolCall)
}

/** 外部 CLI 的 Edit/Write 没有后端 diff：从参数新旧文本拼一个 ± 行的伪 diff 供展开区显示。 */
function argEditDiff(edits: ReturnType<typeof argEditPairs>): string {
  const chunks = edits.map((pair) => {
    const removed = pair.old ? pair.old.split('\n').map((line) => `- ${line}`).join('\n') : ''
    const added = pair.new ? pair.new.split('\n').map((line) => `+ ${line}`).join('\n') : ''
    return [removed, added].filter(Boolean).join('\n')
  })
  const diff = chunks.filter(Boolean).join('\n···\n')
  return diff.length > 4000 ? `${diff.slice(0, 4000)}…` : diff
}

function InlineDiffStats({ additions, removals }: { additions: number; removals: number }) {
  return (
    <span className="shrink-0 font-mono text-[11px] tabular-nums">
      <span className="text-success">+{additions}</span>
      <span className="ml-1 text-red-500/80 dark:text-red-400/80">-{removals}</span>
    </span>
  )
}

function FileMutationDetails({ mutation }: { mutation: FileMutationStructuredContent }) {
  const t = useT()
  const lang = useLang()
  const files = mutation.files ?? []
  const warnings = mutation.warnings ?? []
  const diagnostics = mutation.diagnostics ?? []
  // ponytail: 全局洗掉 `\\?\`（含 diff 头里的 b/\\?\C:\...）；正文行里出现该串的概率可忽略。
  const diff = mutationDiffText(mutation)

  return (
    <div className="space-y-1.5">
      {files.length > 0 && (
        <div>
          <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
            {t.chatToolFileChanges}
          </div>
          <div className="space-y-0.5 text-neutral-500">
            {files.map((file, index) => (
              <div key={`${file.path}-${index}`} className="flex min-w-0 items-center gap-1.5">
                <span className="shrink-0 text-neutral-400 dark:text-neutral-500">
                  {fileOperationLabel(t, file.operation)}
                </span>
                <span className="min-w-0 truncate">{cleanWinPath(file.path)}</span>
                <span className="shrink-0 tabular-nums text-success">
                  +{file.additions}
                </span>
                <span className="shrink-0 tabular-nums text-red-500/80 dark:text-red-400/80">
                  -{file.removals}
                </span>
              </div>
            ))}
          </div>
        </div>
      )}
      {warnings.length > 0 && (
        <div>
          <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
            {t.chatToolWarnings}
          </div>
          <div className="whitespace-pre-wrap break-words text-warning">
            {warnings.join('\n')}
          </div>
        </div>
      )}
      {diagnostics.length > 0 && (
        <div>
          <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
            {t.chatToolDiagnostics}
          </div>
          <div className="whitespace-pre-wrap break-words text-neutral-500">
            {previewValue(diagnostics, 900)}
          </div>
        </div>
      )}
      {diff && (
        <div className="custom-scrollbar max-h-96 overflow-auto">
          <DiffView patch={diff} lang={lang} />
        </div>
      )}
    </div>
  )
}

function fileOperationLabel(t: I18n, operation: string): string {
  switch (operation) {
    case 'create':
      return t.toolCardFileOpCreate
    case 'overwrite':
      return t.toolCardFileOpOverwrite
    case 'edit':
      return t.toolCardFileOpEdit
    case 'delete':
      return t.toolCardFileOpDelete
    case 'noop':
      return t.toolCardFileOpNoop
    default:
      return operation || t.toolCardFileOpOther
  }
}

function fileToolArgumentPreview(t: I18n, toolCall: ToolCallRecord, args: Record<string, unknown> | null): string {
  const rawName = toolRawName(toolCall)
  const path = toolPathArgument(args)
  const query = typeof args?.query === 'string'
    ? args.query.trim()
    : typeof args?.pattern === 'string'
      ? args.pattern.trim()
      : ''
  const glob = typeof args?.glob === 'string' ? args.glob.trim() : ''
  if (rawName === 'write' || rawName === 'write_file') {
    return path ? path : t.toolCardWriteFile
  }
  if (rawName === 'edit' || rawName === 'edit_file') {
    const edits = Array.isArray(args?.edits) ? args.edits : null
    if (edits) {
      const label = countLabel(edits.length, t.toolCardEditOne, t.toolCardEditMany)
      return [path, label].filter(Boolean).join(' · ')
    }
    // Legacy single-edit records (old_string/new_string) from persisted conversations.
    const oldString = typeof args?.old_string === 'string' ? compactText(args.old_string, 80) : ''
    return [path, oldString ? fill(t.toolCardReplace, 'text', oldString) : ''].filter(Boolean).join(' · ')
  }
  if (rawName === 'grep' || rawName === 'search_files') {
    const scope = glob
      ? [path || '.', glob].join(' + ')
      : path
    if (!query && !scope) return ''
    const scopeLabel = scope ? compactText(scope, 120) : ''
    const queryLabel = query ? fill(t.toolCardSearch, 'query', compactText(query, 80)) : ''
    return [queryLabel, scopeLabel].filter(Boolean).join(' · ')
  }
  return ''
}

function getToolName(t: I18n, toolCall: ToolCallRecord): string {
  if (antigravitySchedule(toolCall)) return t.chatNativeSchedule
  const raw = toolActionName(toolCall) || 'Tool'
  const kivio = kivioMcpInvocation(toolCall)
  if (kivio && !['web_search', 'web_fetch', 'knowledge_search', 'mixer_generate_image'].includes(raw)) {
    return kivioMcpWorkLabel(kivio.name, kivio.args)
  }
  const mcp = parseMcpToolCall(toolCall)
  if (mcp) return formatMcpToolLabel(mcp)
  // default 分支要回落的**原始**名（MCP 工具名大小写有意义，归一化后的名字不能拿来显示）。
  const displayName = toolRecordRawName(toolCall) || 'Tool'

  if (raw === 'skill' || raw === 'skill_activate') return 'Activate skill'
  const htmlTool = raw.replace(/^(?:mcp__)?(?:kivio-server|kivio)(?:__|[./])/, '')
  if (htmlTool === 'html_render') return 'Render HTML'
  if (htmlTool === 'html_preview') return 'Preview HTML'
  // 全英文、原形动词（不加 -ed）：直接用工具本名的动词形式，如 Read / Run / Grep / Glob。
  // 目标（文件名 + 行号 / 命令 / pattern）由 getToolTarget 追加。
  switch (raw) {
    case 'read':
    case 'read_file': {
      const toolUri = onDemandToolUri(toolCall)
      if (toolUri !== null) return toolUri ? 'Inspect Kivio tool' : 'Find Kivio tools'
      return 'Read'
    }
    case 'image_view':
      return 'View image'
    case 'write':
    case 'write_file':
      if (onDemandToolUri(toolCall) !== null) return 'Call Kivio tool'
      return 'Write'
    case 'edit':
    case 'edit_file':
      return 'Edit'
    case 'bash':
    case 'run_command':
      return 'Run'
    case 'grep':
    case 'search_files':
      return 'Grep'
    case 'glob':
    case 'glob_files':
    case 'find':
      return 'Glob'
    case 'ls':
    case 'list_dir':
      return 'List'
    case 'stat':
    case 'stat_path':
      return 'Stat'
    case 'delete':
      return 'Delete'
    case 'move':
      return 'Move'
    case 'copy':
      return 'Copy'
    case 'create_dir':
      return 'Create dir'
    default:
      break
  }
  if (raw === 'web_search' || raw === 'search_web') {
    // 结果里带了实际使用的搜索服务名（后端 structured_content.provider），显示为「Web search · Ollama」。
    const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent) ?? {}
    const provider = stringValue(structured.provider)
    return provider ? `Web search · ${provider}` : 'Web search'
  }
  if (raw === 'google_web_search') return 'Google search'
  if (raw === 'x_search') return 'X search'
  if (raw === 'web_fetch') return 'Fetch'
  if (raw === 'web_find_in_page') return 'Find in page'
  if (raw === 'browser_subagent') return 'Browser'
  if (raw === 'knowledge_search') return 'Knowledge search'
  if (raw === 'advisor') return 'Advisor'
  if (raw === 'automation_run') return 'Run automation'
  if (raw === 'automation_list') return 'List automations'
  if (raw === 'automation_get') return 'Get automation'
  if (raw === 'automation_upsert') return 'Save automation'
  if (raw === 'automation_set_enabled') return 'Toggle automation'
  if (raw === 'automation_runs') return 'Automation runs'
  if (raw === 'automation_delete') return 'Delete automation'
  if (raw === 'schedule_create') return t.chatToolScheduleCreate
  if (raw === 'schedule_list') return t.chatToolScheduleList
  if (raw === 'schedule_update') return t.chatToolScheduleUpdate
  if (raw === 'schedule_delete') return t.chatToolScheduleDelete
  if (raw === 'schedule_run_now') return t.chatToolScheduleRun
  if (raw === 'schedule') return t.chatToolScheduleManage
  if (raw === 'schedule_view') return 'View schedule'
  if (raw === 'cron_create') return 'Create cron'
  if (raw === 'cron_delete') return 'Delete cron'
  if (raw === 'cron_list') return 'List crons'
  if (raw === 'schedule_wakeup') return 'Schedule wakeup'
  if (raw === 'sleep') return 'Wait'
  if (raw === 'clock') return 'Clock'
  if (raw === 'wait_tasks') return 'Wait tasks'
  if (raw === 'mixer_vision') return 'Vision'
  if (raw === 'mixer_video_analysis') return 'Video analysis'
  if (raw === 'mixer_generate_image' || raw === 'image_generation') return 'Generate image'
  if (raw === 'image_edit') return 'Edit image'
  if (raw === 'video_gen') return 'Generate video'
  if (raw === 'code_search') return 'Code search'
  if (raw === 'tool_search') return 'Tool search'
  if (raw === 'batch') return 'Batch'
  if (raw === 'eval') return 'Run code'
  if (raw === 'lsp') return 'LSP'
  if (raw === 'view_file_outline') return 'File outline'
  if (raw === 'view_code_item') return 'View symbol'
  if (raw === 'enter_plan_mode') return 'Enter plan mode'
  if (raw === 'exit_plan_mode') return 'Exit plan mode'
  if (raw === 'todo_write' || raw === 'todo_update') return 'Update todos'
  if (raw === 'todo_read') return 'Read todos'
  if (structuredTodoState(toolCall)) return 'Update todos'
  if (raw === 'taskcreate') return 'Create task'
  if (raw === 'taskupdate') return 'Update task'
  if (raw === 'tasklist') return 'List tasks'
  if (raw === 'task_get') return 'Get task'
  if (raw === 'task_output') return 'Task output'
  if (raw === 'bash_output') return 'Command output'
  if (raw === 'kill_task') return 'Stop task'
  if (raw === 'kill_background') return 'Stop command'
  if (raw === 'monitor') return 'Monitor'
  if (raw === 'write_stdin' || raw === 'send_command_input') return 'Send input'
  if (raw === 'command_status') return 'Command status'
  if (raw === 'manage_task') return 'Manage task'
  if (raw === 'enter_worktree') return 'Enter worktree'
  if (raw === 'exit_worktree') return 'Exit worktree'
  if (raw === 'team_create') return 'Create team'
  if (raw === 'team_delete') return 'Delete team'
  if (raw === 'send_message') return 'Send message'
  if (raw === 'list_mcp_resources') return 'List MCP resources'
  if (raw === 'read_mcp_resource') return 'Read MCP resource'
  if (raw === 'update_focus') return 'Focus'
  if (raw === 'update_topic') return 'Update topic'
  if (raw === 'save_plan') return 'Save plan'
  if (raw === 'save_assistant') return 'Save assistant'
  if (raw === 'kivio_inspect') return 'Inspect Kivio'
  if (raw === 'kivio_configure') return 'Configure Kivio'
  if (raw === 'create_goal') return 'Create goal'
  if (raw === 'get_goal') return 'Get goal'
  if (raw === 'update_goal') return 'Update goal'
  if (raw === 'initialize_goal_criteria') return 'Set goal criteria'
  if (raw === 'report_goal_progress') return 'Report goal progress'
  if (raw === 'goal_complete') return 'Complete goal'
  if (raw === 'goal_blocked') return 'Goal blocked'
  if (raw === 'goal_wait') return 'Wait on goal'
  if (raw === 'memory') return 'Memory'
  if (raw === 'memory_read') return 'Read memory'
  if (raw === 'memory_search') return 'Memory search'
  if (raw === 'memory_modify') return 'Update memory'
  if (raw === 'session_search') return 'Search sessions'
  if (raw === 'skill_view') return 'View skill'
  if (raw === 'skill_manage') return 'Manage skill'
  if (raw === 'skills_list') return 'List skills'
  if (raw === 'present_artifacts' && toolCall.source === 'external_cli') return 'Present files'
  if (raw === 'list_subagent_models') return 'Subagent models'
  if (raw === 'define_subagent') return 'Define subagent'
  if (raw === 'manage_subagents') return 'Manage subagents'
  if (raw === 'run_workflow') return 'Run workflow'
  if (raw === 'swarm') {
    const action = firstString(parsedArguments(toolCall)?.action).toLowerCase()
    switch (action) {
      case 'add': return 'Add swarm worker'
      case 'kill': return 'Stop swarm worker'
      case 'status': return 'Check swarm status'
      case 'models': return 'List swarm models'
      case 'model': return 'Switch swarm model'
      case 'title': return 'Set swarm title'
      case 'channel': return 'Swarm channel'
      case 'join': return 'Join swarm'
      default: return 'Swarm'
    }
  }
  if (raw === 'post_message') return 'Post to swarm board'
  if (raw === 'read_board') return 'Read swarm board'
  if (raw === 'swarm_wait') return 'Wait for swarm board'
  if (raw === 'search_marketplace') return 'Search marketplace'
  if (raw === 'list_plugin_accounts') return 'Plugin accounts'
  if (raw === 'request_access') return 'Request access'
  if (raw === 'get_access') return 'Check access'
  if (raw === 'remote_trigger') return 'Remote trigger'
  if (raw === 'push_notification') return 'Notify'
  if (raw === 'think') return 'Think'
  return displayName
}

function stringListTarget(value: unknown): string {
  if (!Array.isArray(value)) return ''
  return value
    .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
    .map((item) => item.trim())
    .join(' · ')
}

function durationArgLabel(lang: Lang, args: Record<string, unknown> | null): string {
  const ms = typeof args?.durationMs === 'number' && Number.isFinite(args.durationMs)
    ? args.durationMs
    : typeof args?.duration_ms === 'number' && Number.isFinite(args.duration_ms)
      ? args.duration_ms
      : undefined
  if (ms !== undefined && ms >= 0) return formatWorkDuration(ms, lang)
  const seconds = typeof args?.delaySeconds === 'number' && Number.isFinite(args.delaySeconds)
    ? args.delaySeconds
    : typeof args?.seconds === 'number' && Number.isFinite(args.seconds)
      ? args.seconds
      : undefined
  if (seconds !== undefined && seconds >= 0) return formatWorkDuration(seconds * 1000, lang)
  return firstString(args?.duration)
}

function urlHostLabel(url: string): string {
  if (!url) return ''
  try {
    return new URL(url).hostname.replace(/^www\./, '')
  } catch {
    return url
  }
}

function firstString(...values: unknown[]): string {
  for (const value of values) {
    if (typeof value === 'string' && value.trim()) return value.trim()
  }
  return ''
}

// 外部 CLI 把命令包成 `"C:\…\pwsh.exe" -Command "git log …"`；行内只显示真正执行的命令（同 Codex/T3 Code）。
const SHELL_WRAPPER = /^\s*"?(?:[^"]*[\\/])?(?:pwsh|powershell|cmd|bash|zsh|sh)(?:\.exe)?"?(?:\s+-(?:NoProfile|NoLogo|NonInteractive|ExecutionPolicy\s+\S+))*\s+(?:-Command|-c|-lc|\/c)\s+([\s\S]+)$/i

function unwrapShellCommand(command: string): string {
  const inner = SHELL_WRAPPER.exec(command)?.[1].trim()
  if (!inner) return command
  return /^(["'])[\s\S]*\1$/.test(inner) ? inner.slice(1, -1).replace(/\\(["\\])/g, '$1') : inner
}

function shellToolArguments(toolCall: ToolCallRecord, args: Record<string, unknown> | null) {
  // The live preview may end mid-JSON. External shell calls also carry the original input.
  return args ?? (toolCall.source === 'external_cli' && !toolCall.sensitive
    ? objectValue(toolCall.structured_content ?? toolCall.structuredContent)
    : null)
}

/** 只取路径最后一段（Cursor 行内用文件名而非全路径）：`src/a/Lens.tsx` → `Lens.tsx`。 */
function basename(path: string): string {
  const trimmed = path.trim().replace(/[\\/]+$/, '')
  const idx = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'))
  return idx >= 0 ? trimmed.slice(idx + 1) : trimmed
}

function fileDisplayPath(toolCall: ToolCallRecord, path: string): string {
  const title = toolRecordRawName(toolCall)
  if (toolCall.source === 'external_cli' && title.startsWith('File ')) {
    const relativePath = title.slice(5).trim().replace(/\\/g, '/').replace(/^\.\//, '')
    const fullPath = path.replace(/\\/g, '/')
    if (relativePath && !/^(?:[a-z]:)?\//i.test(relativePath) && !relativePath.split('/').includes('..') &&
      (fullPath === relativePath || fullPath.endsWith('/' + relativePath))) {
      return relativePath
    }
  }
  return basename(path)
}

/** read 的行号范围 `L起-止`：优先用结果里的真实 start/end（structured_content 保留了
 *  ReadFileResult），流式未出结果时回退到请求窗口 offset/limit；整文件读取则为空。 */
function readLineLabel(toolCall: ToolCallRecord, args: Record<string, unknown> | null): string {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const start = numberValue(structured?.start_line ?? structured?.startLine ?? args?.StartLine)
  const end = numberValue(structured?.end_line ?? structured?.endLine ?? args?.EndLine)
  if (start > 0 && end > 0) return `L${start}-${end}`
  const offset = numberValue(args?.offset)
  const limit = numberValue(args?.limit)
  if (offset > 0) return limit > 0 ? `L${offset}-${offset + limit - 1}` : `L${offset}+`
  return ''
}

interface ReadFileView {
  startLine: number
  content: string
  /** 后端 ReadFileResult.warnings：续读通知（`[Showing lines … Use offset=N to continue.]`）。 */
  notices: string[]
  omitLineNumbers?: boolean
}

function unwrapOpenCodeReadXml(raw: string, startLine = 1): ReadFileView | null {
  const match = /^\s*<path>[\s\S]*?<\/path>\s*<type>\s*(file|directory)\s*<\/type>\s*<(content|entries)>([\s\S]*?)(?:<\/\2>([\s\S]*))?$/i.exec(raw)
  if (!match) return null
  const isDir = match[1].toLowerCase() === 'directory' || match[2].toLowerCase() === 'entries'
  const body = match[3].replace(/^\n/, '').replace(/\n$/, '')
  const trailing = (match[4] ?? '').trim()
  return {
    startLine: Math.max(1, startLine),
    content: body,
    notices: trailing ? [trailing] : [],
    omitLineNumbers: isDir,
  }
}

/** read 文本结果的结构化内容（ReadFileResult 或 OpenCode XML 包装）。 */
function structuredReadFile(toolCall: ToolCallRecord): ReadFileView | null {
  const rawName = toolRawName(toolCall)
  if (rawName !== 'read' && rawName !== 'read_file') return null
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured && typeof structured.content === 'string' && typeof structured.total_lines === 'number') {
    return {
      startLine: numberValue(structured.start_line),
      content: structured.content,
      notices: stringArrayValue(structured.warnings),
    }
  }
  const rawText = toolCall.result_preview ?? toolCall.resultPreview ?? (typeof toolCall.result === 'string' ? toolCall.result : '')
  if (typeof rawText === 'string' && rawText.includes('<path>') && rawText.includes('<type>')) {
    const args = parsedArguments(toolCall)
    const offset = typeof args?.offset === 'number' && args.offset >= 1 ? Math.floor(args.offset) : 1
    return unwrapOpenCodeReadXml(rawText, offset)
  }
  return null
}

const READ_PREVIEW_MAX_LINES = 12
const READ_PREVIEW_MAX_LINE_CHARS = 160

/** 展开区「结果」：保留换行的前几行（带行号）+ 省略计数 + 末尾续读通知，与模型看到的
 *  尾注一致。不走 compact()：把两千行正文压成一段 220 字的糊，续读提示也跟着糊掉。 */
function formatReadFilePreview(t: I18n, view: ReadFileView): string {
  const lines = view.content ? view.content.split('\n') : []
  const shown = lines.slice(0, READ_PREVIEW_MAX_LINES)
  const start = Math.max(1, view.startLine)
  const parts = shown.map((line, index) => {
    const body =
      line.length > READ_PREVIEW_MAX_LINE_CHARS ? `${line.slice(0, READ_PREVIEW_MAX_LINE_CHARS)}…` : line
    return view.omitLineNumbers ? body : `${start + index}  ${body}`
  })
  const hidden = lines.length - shown.length
  if (hidden > 0) parts.push(fill(t.toolCardMoreLines, 'n', hidden))
  parts.push(...view.notices)
  return parts.join('\n')
}

/** 折叠行的「目标」：以输入参数为主（文件名 / 命令 / pattern / url），不含动词、不含结果。
 *  Cursor 风格 —— 行内只呈现「动词 + 目标」，其余细节（结果、diff、错误）放展开区。 */
function getToolTarget(t: I18n, lang: Lang, toolCall: ToolCallRecord): string {
  const schedule = antigravitySchedule(toolCall)
  if (schedule) {
    const delay = schedule.seconds === undefined ? '' : fill(t.chatNativeScheduleDelay, 'n', schedule.seconds)
    return [delay, compactText(schedule.prompt, 120)].filter(Boolean).join(' · ')
  }
  const raw = toolActionName(toolCall)
  const kivio = kivioMcpInvocation(toolCall)
  if (kivio && !['web_search', 'web_fetch', 'knowledge_search', 'mixer_generate_image'].includes(raw)) {
    return compactText(kivioMcpWorkTarget(kivio.name, kivio.args), 140)
  }
  const mcp = parseMcpToolCall(toolCall)
  if (mcp) {
    return summarizeMcpArguments(parsedArguments(toolCall))
  }
  if (raw === 'read' || raw === 'read_file' || raw === 'write' || raw === 'write_file') {
    const toolUri = onDemandToolUri(toolCall)
    if (toolUri !== null) return compactText(toolUri, 140)
  }
  const args = parsedArguments(toolCall)
  const path = toolPathArgument(args)
  const primary = ((): string => {
    switch (raw) {
      case 'skill':
      case 'skill_activate':
        return firstString(args?.name, args?.skill)
      case 'read':
      case 'read_file': {
        if (path) return [fileDisplayPath(toolCall, path), readLineLabel(toolCall, args)].filter(Boolean).join(' ')
        const paths = Array.isArray(args?.paths)
          ? args.paths.filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
          : []
        if (paths.length === 1) return basename(paths[0])
        if (paths.length > 1) return fill(t.toolCardFileCount, 'n', paths.length)
        return ''
      }
      case 'image_view':
        return basename(path)
      case 'write':
      case 'write_file':
      case 'edit':
      case 'edit_file': {
        const mutation = structuredFileMutation(toolCall)
        if (mutation && (mutation.files?.length ?? 0) > 1) {
          return fill(t.toolCardFileCount, 'n', mutation.files!.length)
        }
        const target = (mutation && fileMutationTarget(t, mutation)) || path
        return fileDisplayPath(toolCall, target)
      }
      case 'bash':
      case 'run_command': {
        const commandArgs = shellToolArguments(toolCall, args)
        return compactText(firstString(
          commandArgs?.description,
          commandArgs?.toolSummary,
          unwrapShellCommand(firstString(commandArgs?.command)),
          commandArgs?.job_id,
          commandArgs?.jobId,
          !toolCall.sensitive && isAcpToolCall(toolCall) ? toolRecordRawName(toolCall) : '',
        ), 160)
      }
      case 'grep':
      case 'search_files':
        return compactText(firstString(args?.query, args?.pattern, args?.search_term, args?.SearchTerm), 140)
      case 'glob':
      case 'glob_files':
      case 'find': {
        const pattern = compactText(firstString(args?.pattern, args?.glob), 140)
        const dir = firstString(args?.path, args?.SearchDirectory)
        return dir && dir !== '.' ? `${pattern} · ${basename(dir)}` : pattern
      }
      case 'ls':
      case 'list_dir':
      case 'stat':
      case 'stat_path':
      case 'delete':
      case 'create_dir':
        return path
      case 'view_file_outline':
        return basename(path)
      case 'view_code_item': {
        const symbol = firstString(stringListTarget(args?.nodePaths ?? args?.NodePaths), args?.symbol, args?.name)
        return compactText([symbol, basename(path)].filter(Boolean).join(' · '), 140)
      }
      case 'lsp': {
        const op = firstString(args?.operation, args?.action, args?.method)
        return compactText([op, basename(path)].filter(Boolean).join(' · '), 140)
      }
      case 'move':
      case 'copy': {
        const from = firstString(args?.source, args?.from, args?.src, args?.path)
        const to = firstString(args?.destination, args?.to, args?.dest, args?.target)
        return [from, to].filter(Boolean).join(' → ')
      }
      case 'web_fetch':
        return compactText(firstString(args?.url, args?.Url), 140)
      case 'web_find_in_page': {
        const pattern = firstString(args?.pattern, args?.query)
        const host = urlHostLabel(firstString(args?.url, args?.Url))
        return compactText([pattern, host].filter(Boolean).join(' · '), 140)
      }
      case 'browser_subagent':
        return compactText(firstString(args?.taskName, args?.TaskName, args?.task, args?.Task), 140)
      case 'web_search':
      case 'search_web':
      case 'google_web_search':
      case 'x_search':
      case 'code_search':
      case 'knowledge_search':
      case 'tool_search':
      case 'memory_search':
      case 'session_search':
      case 'search_marketplace':
        return compactText(firstString(args?.query, args?.pattern, stringListTarget(args?.queries)), 140)
      case 'memory':
        return compactText([firstString(args?.action), firstString(args?.target, args?.key, args?.content)].filter(Boolean).join(' · '), 140)
      case 'memory_read':
      case 'memory_modify':
        return compactText(firstString(args?.key, args?.topic, args?.path, args?.query), 140)
      case 'skill_view':
      case 'skill_manage':
      case 'skills_list':
        return compactText([firstString(args?.action), firstString(args?.name, args?.skill, args?.category)].filter(Boolean).join(' · '), 140)
      case 'batch': {
        const calls = Array.isArray(args?.tool_calls) ? args.tool_calls : Array.isArray(args?.calls) ? args.calls : null
        return calls?.length ? `${calls.length} calls` : ''
      }
      case 'eval':
        return compactText(firstString(args?.description, args?.language, args?.code), 140)
      case 'advisor':
        return compactText(firstString(args?.question), 140)
      case 'schedule_create':
      case 'schedule_update':
      case 'schedule_delete':
      case 'schedule_view':
        return compactText(firstString(args?.name, args?.id, args?.prompt), 140)
      case 'cron_create':
      case 'cron_delete':
      case 'cron_list':
        return compactText(firstString(args?.cron, args?.schedule, args?.prompt, args?.id), 140)
      case 'schedule_wakeup':
        return compactText([durationArgLabel(lang, args), firstString(args?.reason, args?.prompt)].filter(Boolean).join(' · '), 140)
      case 'sleep':
        return compactText(durationArgLabel(lang, args), 80)
      case 'clock':
        return compactText(firstString(args?.currentTime) || durationArgLabel(lang, args), 80)
      case 'wait_tasks': {
        const ids = Array.isArray(args?.task_ids) ? args.task_ids
          : Array.isArray(args?.taskIds) ? args.taskIds
          : Array.isArray(args?.agents) ? args.agents
          : null
        const label = ids?.length ? `${ids.length} tasks` : firstString(args?.task_id, args?.taskId, args?.agent)
        return compactText([label, durationArgLabel(lang, args)].filter(Boolean).join(' · '), 120)
      }
      case 'task_get':
      case 'task_output':
      case 'kill_task':
        return compactText(firstString(args?.subject, args?.taskId, args?.task_id, args?.id), 120)
      case 'bash_output':
      case 'kill_background':
        return compactText(firstString(args?.job_id, args?.jobId), 120)
      case 'monitor':
        return compactText(firstString(args?.description, args?.command), 140)
      case 'write_stdin':
      case 'send_command_input':
        return compactText(firstString(args?.chars, args?.input, args?.Input, args?.commandId, args?.CommandId), 120)
      case 'command_status':
        return compactText(firstString(args?.commandId, args?.CommandId), 120)
      case 'manage_task': {
        const rawTaskId = firstString(args?.taskId, args?.TaskId, args?.session_id, args?.pid)
        return compactText([firstString(args?.action, args?.Action), rawTaskId ? compactTaskId(rawTaskId) : ''].filter(Boolean).join(' · '), 120)
      }
      case 'enter_plan_mode':
      case 'exit_plan_mode':
        return compactText(firstString(args?.reason), 120)
      case 'enter_worktree':
      case 'exit_worktree':
        return compactText(firstString(args?.name, args?.branch, path), 120)
      case 'team_create':
      case 'team_delete':
        return compactText(firstString(args?.team_name, args?.name), 120)
      case 'send_message':
        return compactText([
          firstString(args?.to, args?.agent, args?.recipient, args?.Recipient),
          firstString(args?.summary, args?.message, args?.Message),
        ].filter(Boolean).join(' · '), 120)
      case 'list_mcp_resources':
      case 'read_mcp_resource':
        return compactText([firstString(args?.server), firstString(args?.uri)].filter(Boolean).join(' · '), 140)
      case 'update_focus':
        return compactText(firstString(args?.focus), 140)
      case 'update_topic':
        return compactText(firstString(args?.topic, args?.title, args?.summary), 140)
      case 'present_artifacts': {
        const files = Array.isArray(args?.paths) ? args.paths : Array.isArray(args?.files) ? args.files : null
        if (files?.length === 1 && typeof files[0] === 'string') return basename(files[0])
        if (files?.length) return fill(t.toolCardFileCount, 'n', files.length)
        return basename(path)
      }
      case 'list_subagent_models':
        return compactText(firstString(args?.provider), 120)
      case 'save_plan':
        return compactText(firstString(args?.title, args?.plan_id), 140)
      case 'save_assistant':
        return compactText(firstString(args?.name), 120)
      case 'kivio_inspect':
        return compactText(firstString(args?.topic), 80)
      case 'kivio_configure': {
        const action = firstString(args?.action).replaceAll('_', ' ')
        const subject = firstString(args?.id, args?.source)
        return compactText([action, subject].filter(Boolean).join(' · '), 140)
      }
      case 'create_goal':
      case 'get_goal':
      case 'update_goal':
        return compactText(firstString(args?.objective, args?.goal, args?.title, args?.content), 140)
      case 'initialize_goal_criteria': {
        const criteria = Array.isArray(args?.criteria) ? args.criteria : null
        if (criteria?.length === 1) {
          const single = objectValue(criteria[0])
          return compactText(firstString(single?.text) || '1 criterion', 140)
        }
        return criteria?.length ? `${criteria.length} criteria` : ''
      }
      case 'report_goal_progress':
      case 'goal_complete':
        return compactText(firstString(args?.summary), 140)
      case 'goal_blocked':
      case 'goal_wait':
        return compactText(firstString(args?.reason), 140)
      case 'define_subagent':
        return compactText(firstString(args?.Name, args?.name), 120)
      case 'manage_subagents': {
        const action = firstString(args?.Action, args?.action)
        const ids = stringListTarget(args?.ConversationIds ?? args?.conversationIds ?? args?.conversation_ids)
        return compactText([action, ids].filter(Boolean).join(' · '), 120)
      }
      case 'run_workflow':
        return compactText(firstString(args?.Description, args?.description, args?.ScriptPath), 140)
      case 'swarm': {
        const action = firstString(args?.action).toLowerCase()
        const handle = firstString(args?.name).replace(/^@/, '')
        const channel = firstString(args?.channel).replace(/^#/, '')
        const rawOutput = objectValue(objectValue(toolCall.structured_content ?? toolCall.structuredContent)?.rawOutput)
        const model = firstString(rawOutput?.model, args?.model)
        if (action === 'add') {
          const taskCount = Array.isArray(args?.tasks) ? args.tasks.length : 0
          const count = Math.max(taskCount, numberValue(args?.n))
          const who = count > 1
            ? (handle ? `@${handle}-1..${count}` : `${count} workers`)
            : (handle ? `@${handle}` : '')
          return compactText([who, model].filter(Boolean).join(' · '), 120)
        }
        if (action === 'kill') return handle ? `@${handle}` : ''
        if (action === 'model') return compactText([handle ? `@${handle}` : '', model].filter(Boolean).join(' → '), 120)
        if (action === 'title') return compactText(firstString(args?.title), 120)
        if (action === 'channel') return compactText([firstString(args?.op), channel ? `#${channel}` : ''].filter(Boolean).join(' · '), 120)
        if (action === 'join') return compactText(firstString(args?.swarm), 120)
        return compactText([firstString(args?.action), handle ? `@${handle}` : firstString(args?.title)].filter(Boolean).join(' · '), 120)
      }
      case 'post_message': {
        const channel = firstString(args?.channel).replace(/^#/, '')
        const tag = channel && channel !== 'main' ? `#${channel}` : ''
        return compactText([tag, firstString(args?.message, args?.content, args?.body)].filter(Boolean).join(' · '), 120)
      }
      case 'read_board': {
        if (args?.status === true) return 'status'
        const channel = firstString(args?.channel).replace(/^#/, '')
        return channel && channel !== 'main' && channel !== '*' ? `#${channel}` : ''
      }
      case 'swarm_wait':
        return compactText(firstString(args?.channel, args?.reason), 120)
      case 'request_access':
      case 'get_access':
        return compactText(firstString(path, args?.reason), 140)
      case 'remote_trigger':
        return compactText(firstString(args?.action, args?.name, args?.id), 120)
      case 'push_notification':
        return compactText(firstString(args?.title, args?.message), 120)
      case 'think':
        return compactText(firstString(args?.thought, args?.content), 120)
      case 'automation_run':
      case 'automation_get':
      case 'automation_set_enabled':
      case 'automation_runs':
      case 'automation_delete':
        return compactText(firstString(args?.id, args?.name), 140)
      case 'automation_upsert': {
        const graph = args?.automation
        const name = graph && typeof graph === 'object' && !Array.isArray(graph)
          ? firstString((graph as Record<string, unknown>).name)
          : ''
        return compactText(name || firstString(args?.id), 140)
      }
      case 'todo_write': {
        // 清单被清空（全部完成）时结构化快照是空表，计数改看本次写入的参数。
        const snapshot = structuredTodoState(toolCall)?.items
        const counts = formatTodoCounts(snapshot?.length ? snapshot : normalizeTodoItems(args?.todos ?? args?.steps ?? args?.items))
        return counts || compactText(firstString(args?.objective, args?.content), 140)
      }
      case 'taskcreate': {
        const counts = formatTodoCounts(structuredTodoState(toolCall)?.items)
        return counts || compactText(firstString(args?.subject, args?.content), 140)
      }
      case 'taskupdate': {
        const counts = formatTodoCounts(structuredTodoState(toolCall)?.items)
        if (counts) return counts
        const status = typeof args?.status === 'string' ? todoStatusLabel(t, args.status) : ''
        const target = firstString(args?.subject, args?.taskId, args?.id, args?.task_id)
        return [status, compactText(target, 120)].filter(Boolean).join(' · ')
      }
      case 'tasklist':
        return formatTodoCounts(structuredTodoState(toolCall)?.items)
      case 'todo_update':
        return compactText(firstString(args?.content, args?.id), 120)
      case 'mixer_vision': {
        const count = numberValue(args?.images)
        if (count > 0) return countLabel(count, t.toolCardImageOne, t.toolCardImageMany)
        return compactText(basename(path) || firstString(args?.image_url, args?.url, args?.question, args?.prompt), 120)
      }
      case 'mixer_video_analysis': {
        const count = numberValue(args?.videos)
        return count > 0 ? countLabel(count, t.toolCardVideoOne, t.toolCardVideoMany) : ''
      }
      case 'mixer_generate_image':
      case 'image_generation':
      case 'image_edit':
      case 'video_gen':
        return compactText(firstString(args?.prompt, args?.revisedPrompt), 140)
      default:
        return formatTodoCounts(structuredTodoState(toolCall)?.items)
    }
  })()
  return primary || (isAcpToolCall(toolCall) ? '' : getArgumentPreview(t, toolCall))
}

function getArgumentPreview(t: I18n, toolCall: ToolCallRecord): string {
  const schedule = antigravitySchedule(toolCall)
  if (schedule) return schedule.prompt
  if (isKivioToolDraft(toolCall)) return ''
  const rawName = toolRawName(toolCall)
  const args = parsedArguments(toolCall)
  if (['read', 'read_file', 'edit', 'edit_file', 'write', 'write_file'].includes(rawName) && isAcpToolCall(toolCall)) {
    const path = toolPathArgument(args)
    if (path) {
      const target = [path, readLineLabel(toolCall, args)].filter(Boolean).join(' ')
      const options = { ...args }
      for (const key of ['Path', 'path', 'filePath', 'file_path', 'target_file', 'StartLine', 'EndLine']) delete options[key]
      return Object.keys(options).length ? `${target}\n\n${previewValue(options, 800)}` : target
    }
  }
  if (!toolCall.sensitive && (rawName === 'bash' || rawName === 'run_command')) {
    const commandArgs = shellToolArguments(toolCall, args)
    if (typeof commandArgs?.command === 'string' && commandArgs.command.trim()) {
      const { command, ...options } = commandArgs
      for (const noiseKey of ['toolSummary', 'WaitMsBeforeAsync', 'NotificationTimeoutSeconds', 'IsDaemon', 'description', 'commandActions']) {
        delete options[noiseKey]
      }
      return Object.keys(options).length ? `${command}\n\n${previewValue(options, 800)}` : command
    }
  }
  if (rawName === 'todo_write') {
    const todos = normalizeTodoItems(args?.todos ?? args?.steps)
    const counts = formatTodoCounts(todos)
    return counts
      ? fill(t.toolCardTodoList, 'counts', counts)
      : todos.length ? fill(t.toolCardTodoItems, 'n', todos.length) : t.toolCardTodoReplace
  }
  if (rawName === 'todo_update') {
    const content = typeof args?.content === 'string' ? compactText(args.content, 120) : ''
    const status = typeof args?.status === 'string' ? todoStatusLabel(t, args.status) : ''
    const id = typeof args?.id === 'string' ? compactText(args.id, 80) : ''
    const target = content || id
    return [t.toolCardTodoUpdate, status, target].filter(Boolean).join(' · ')
  }
  const fileMutation = structuredFileMutation(toolCall)
  if (fileMutation) {
    return fileMutationPreview(t, fileMutation)
  }
  const fileArgsPreview = fileToolArgumentPreview(t, toolCall, args)
  if (fileArgsPreview) return fileArgsPreview
  if (rawName === 'mixer_vision') {
    const imageCount = typeof args?.images === 'number' ? args.images : null
    const provider = typeof args?.provider === 'string' ? args.provider : ''
    const model = typeof args?.model === 'string' ? args.model : ''
    const imageLabel = imageCount == null
      ? t.toolCardImages
      : countLabel(imageCount, t.toolCardImageOne, t.toolCardImageMany)
    const modelLabel = [provider, model].filter(Boolean).join(' / ')
    return modelLabel ? `${imageLabel} · ${modelLabel}` : imageLabel
  }
  if (rawName === 'mixer_generate_image') {
    const prompt = typeof args?.prompt === 'string' ? compactText(args.prompt, 140) : ''
    const size = typeof args?.size === 'string' && args.size ? args.size : ''
    const quality = typeof args?.quality === 'string' && args.quality ? args.quality : ''
    const count = typeof args?.n === 'number' && Number.isFinite(args.n) ? countLabel(args.n, t.toolCardImageOne, t.toolCardImageMany) : ''
    return [prompt, size, quality, count].filter(Boolean).join(' · ')
  }
  if (kivioMcpInvocation(toolCall)?.name === 'kivio_web_fetch') return stringValue(args?.url)
  if (isAcpToolCall(toolCall)) return args && Object.keys(args).length ? previewValue(args, 800) : ''
  return (
    toolCall.argument_preview ||
    toolCall.argumentPreview ||
    toolCall.argumentsPreview ||
    previewValue(toolCall.arguments ?? toolCall.args ?? toolCall.input)
  )
}

// The disclosure needs to know whether it can open. Read and format the payload
// only when its body mounts, including for historical result-only records.
function resultPreviewReader(t: I18n, toolCall: ToolCallRecord): (() => string) | null {
  if (isKivioToolDraft(toolCall)) return null
  const rawName = toolRawName(toolCall)
  const todoItems = structuredTodoState(toolCall)?.items
  if (rawName === 'todo_write' || rawName === 'todo_update' || todoItems) {
    if (normalizeToolCallStatus(toolCall.status) !== 'completed') return null
    return () => {
      if (structuredTodoCleared(toolCall)) return t.toolCardTodoAllDone
      const counts = formatTodoCounts(todoItems)
      return counts ? fill(t.toolCardTodoSyncedCounts, 'counts', counts) : t.toolCardTodoSynced
    }
  }
  const fileMutation = structuredFileMutation(toolCall)
  if (fileMutation) {
    const label = fileMutation.ok === false ? t.toolCardFileNotApplied : t.toolCardFileApplied
    return () => fill(label, 'target', fileMutationPreview(t, fileMutation))
  }
  const readFile = structuredReadFile(toolCall)
  if (readFile) {
    return readFile.content || readFile.notices.length ? () => formatReadFilePreview(t, readFile) : null
  }
  const kivioText = kivioMcpInvocation(toolCall) ? kivioMcpResultText(toolCall) : undefined
  if (kivioText?.trim()) return () => kivioText
  if (parseMcpToolCall(toolCall)) {
    const unwrapped =
      unwrapMcpResultText(toolCall.result)
      ?? unwrapMcpResultText(toolCall.output)
      ?? unwrapMcpResultText(toolCall.result_preview ?? toolCall.resultPreview)
    if (unwrapped?.trim()) return () => formatToolResultPreview(unwrapped)
  }
  const stored = toolCall.result_preview || toolCall.resultPreview
  if (stored) return stored.trim() ? () => formatToolResultPreview(stored) : null
  const value = toolCall.result ?? toolCall.output
  if (value == null || (typeof value === 'string' && !value.trim())) return null
  return () => formatToolResultPreview(previewValue(value))
}

function compactToolError(error: string): string {
  return compactText(error, 260)
}

function ToolTypeIcon({ toolCall, status }: { toolCall: ToolCallRecord; status: ToolCallStatus }) {
  // 行首按工具类型显示图标；运行/完成/待执行用工具图标本身，出错/跳过/取消保留专用状态图标。
  const prevStatusRef = useRef(status)
  const isDone = status === 'completed' || status === 'success'
  const wasDone = prevStatusRef.current === 'completed' || prevStatusRef.current === 'success'
  const justCompleted = isDone && !wasDone
  const isBad = status === 'error' || status === 'cancelled' || status === 'skipped'
  const wasBad =
    prevStatusRef.current === 'error' ||
    prevStatusRef.current === 'cancelled' ||
    prevStatusRef.current === 'skipped'
  const justFailed = isBad && !wasBad
  useEffect(() => {
    prevStatusRef.current = status
  }, [status])
  if (status === 'error') {
    return <AlertCircle className={`shrink-0 text-neutral-400 dark:text-neutral-500${justFailed ? ' chat-motion-pop' : ''}`} size={14} strokeWidth={1.9} />
  }
  if (status === 'skipped') {
    return <CircleSlash className={`shrink-0${justFailed ? ' chat-motion-pop' : ''}`} size={14} strokeWidth={1.9} />
  }
  if (status === 'cancelled') {
    return <XCircle className={`shrink-0${justFailed ? ' chat-motion-pop' : ''}`} size={14} strokeWidth={1.9} />
  }
  const iconMotion = status === 'running' ? ' animate-pulse' : justCompleted ? ' chat-motion-pop' : ''
  const mcp = parseMcpToolCall(toolCall)
  const brand = resolveToolBrand(toolCall)
  if (mcp) {
    if (brand) {
      return <ToolBrandIcon brand={brand} size={14} className={`shrink-0 text-neutral-400 dark:text-neutral-500${iconMotion}`} />
    }
    return (
      <McpIcon
        className={`shrink-0 text-neutral-400 dark:text-neutral-500${iconMotion}`}
        size={14}
        strokeWidth={1.85}
        data-tool-icon="mcp"
      />
    )
  }
  const resolvedGlyph = toolGlyph(toolCall)
  const raw = toolRawName(toolCall)
  const isBrandPrimary = raw === 'x_search' || raw === 'google_web_search' || raw === 'web_search' || raw === 'search_web'
  if (brand && isBrandPrimary) {
    return <ToolBrandIcon brand={brand} size={14} className={`shrink-0 text-neutral-400 dark:text-neutral-500${iconMotion}`} />
  }
  if (!resolvedGlyph && isKivioServerToolCall(toolCall)) {
    return <img src="/kivio-server.png" alt="" aria-hidden="true" width={14} height={14}
      className={`shrink-0 scale-175 object-contain${iconMotion}`} />
  }
  if (!resolvedGlyph && brand) {
    return <ToolBrandIcon brand={brand} size={14} className={`shrink-0 text-neutral-400 dark:text-neutral-500${iconMotion}`} />
  }
  const Glyph = resolvedGlyph?.Icon ?? ToolGenericIcon
  const iconId = resolvedGlyph?.iconId
  if (status === 'running') {
    return (
      <Glyph
        className="shrink-0 text-neutral-400 dark:text-neutral-500 animate-pulse"
        size={14}
        strokeWidth={1.85}
        data-tool-icon={iconId}
      />
    )
  }
  if (isDone) {
    return (
      <Glyph
        className={`shrink-0 text-neutral-400 dark:text-neutral-500${justCompleted ? ' chat-motion-pop' : ''}`}
        size={14}
        strokeWidth={1.85}
        data-tool-icon={iconId}
      />
    )
  }
  return (
    <Glyph
      className="shrink-0 text-neutral-400 dark:text-neutral-500"
      size={14}
      strokeWidth={1.85}
      data-tool-icon={iconId}
    />
  )
}

function sameArrayItems<T>(a: readonly T[], b: readonly T[]): boolean {
  if (a === b) return true
  if (a.length !== b.length) return false
  for (let i = 0; i < a.length; i += 1) {
    if (a[i] !== b[i]) return false
  }
  return true
}

export function ToolCallCluster({
  segments,
  toolCalls,
  toolCallById,
  messageStreaming,
  latestReasoning,
  activityCount,
  revealReasoning,
  onExpand,
  children,
}: {
  segments: ChatMessageSegment[]
  toolCalls: ToolCallRecord[]
  toolCallById: ReadonlyMap<string, ToolCallRecord>
  messageStreaming: boolean
  latestReasoning?: { text: string; streaming: boolean }
  activityCount?: number
  revealReasoning?: number
  onExpand?: () => void
  children: () => ReactNode
}) {
  const t = useT()
  const lang = useLang()
  const previewEnabled = useContext(ReasoningPreviewContext)
  const [open, setOpen] = useWorkDisclosure('cluster', segments[0]?.id)
  const appliedReveal = useRef<number>()
  useLayoutEffect(() => {
    if (revealReasoning === undefined || appliedReveal.current === revealReasoning) return
    appliedReveal.current = revealReasoning
    if (!open) setOpen(true)
  }, [open, revealReasoning, setOpen])
  const stableSegmentsRef = useRef(segments)
  if (!sameArrayItems(stableSegmentsRef.current, segments)) stableSegmentsRef.current = segments
  const stableSegments = stableSegmentsRef.current
  const stableToolCallsRef = useRef(toolCalls)
  if (!sameArrayItems(stableToolCallsRef.current, toolCalls)) stableToolCallsRef.current = toolCalls
  const stableToolCalls = stableToolCallsRef.current
  const summary = useMemo(
    () => summarizeToolGroup(stableSegments, stableToolCalls, toolCallById, messageStreaming),
    [stableSegments, stableToolCalls, toolCallById, messageStreaming],
  )
  let activeTool: ToolCallRecord | undefined
  if (messageStreaming) {
    for (let index = toolCalls.length - 1; index >= 0; index -= 1) {
      const status = normalizeToolCallStatus(toolCalls[index].status)
      if (status === 'running' || status === 'pending') {
        activeTool = toolCalls[index]
        break
      }
    }
  }
  const reasoningOnly = toolCalls.length === 0
  const showReasoning = reasoningOnly || (messageStreaming && !activeTool && Boolean(latestReasoning))
  const currentTool = activeTool ?? toolCalls[toolCalls.length - 1]
  const currentStatus = currentTool ? normalizeToolCallStatus(currentTool.status) : undefined
  // 折叠行不报错：失败的探查命令是常态，行首仍用工具图标（展开后单行保留错误图标）。
  const displayStatus = currentStatus === 'error'
    || (!messageStreaming && (currentStatus === 'running' || currentStatus === 'pending'))
    ? 'completed' : currentStatus
  const showLiveTool = !open && !showReasoning && messageStreaming && currentTool
  const imageRead = showLiveTool && isImageReadToolCall(currentTool)
  const target = showLiveTool && !imageRead ? getToolTarget(t, lang, currentTool) : ''
  // Codex-style summaries title each step as **heading**; the one-line preview shows plain text.
  const reasoningPreview = !open && showReasoning && messageStreaming && previewEnabled
    ? latestReasoning?.text.trimEnd().split(/[\r\n]/).pop()?.replace(/\*\*/g, '').trim()
    : ''

  return (
    <div className="not-prose min-w-0 py-1 text-[15px] leading-6 text-[var(--text-muted)]" data-tool-call-cluster>
      <button
        type="button"
        aria-expanded={open}
        title={reasoningOnly && (activityCount ?? segments.length) === 1 ? (open ? t.chatMsgThinkingCollapse : t.chatMsgThinkingExpand) : undefined}
        data-chat-disclosure
        data-tauri-drag-region="false"
        className="flex min-h-6 w-full min-w-0 items-center gap-2 rounded-md text-left text-[13px]/5 font-normal transition-colors hover:text-foreground focus-visible:text-foreground [&>svg:first-child]:grayscale"
        onClick={() => {
          if (!open) onExpand?.()
          setOpen(!open)
        }}
      >
        {showReasoning ? <Brain size={14} className="shrink-0 text-neutral-400 dark:text-neutral-500" /> :
          currentTool && displayStatus ? <ToolTypeIcon toolCall={currentTool} status={displayStatus} /> : <ToolGenericIcon size={14} className="shrink-0" />}
        <span className={`min-w-0 truncate${target || reasoningPreview ? ' max-w-[60%] shrink-0' : ''}${activeTool && currentStatus === 'running' ? ' chat-motion-tool-shimmer' : ''}`}>
          {open ? t.chatToolActivitiesCount.replace('{n}', String(activityCount ?? segments.length)) :
            showReasoning ? (messageStreaming && latestReasoning?.streaming ? t.chatMsgThinking : t.chatMsgThought) :
              messageStreaming && currentTool ? (imageRead
                ? imageReadStatus(Boolean(activeTool), imageReadCount(currentTool))
                : getToolName(t, currentTool)) : summary.text}
        </span>
        {reasoningPreview && (
          <span className="min-w-0 truncate" data-testid="reasoning-preview">{reasoningPreview}</span>
        )}
        {target && (
          <span className="min-w-0 truncate">{target}</span>
        )}
        {(open || messageStreaming || reasoningOnly) && summary.stoppedCount > 0 && <span className="shrink-0">{t.chatToolStoppedCount.replace('{n}', String(summary.stoppedCount))}</span>}
        <ChevronDown size={12} aria-hidden="true" className={`shrink-0 text-neutral-400 transition-transform ${open ? 'rotate-180' : ''}`} />
      </button>
      <ChatDisclosureBody open={open}>
        {() => <div data-work-scroll className="custom-scrollbar mt-1 max-h-80 space-y-1 overflow-x-hidden overflow-y-auto">{children()}</div>}
      </ChatDisclosureBody>
    </div>
  )
}

function McpArgumentList({ entries }: { entries: McpArgumentEntry[] }) {
  return (
    <dl className="mt-0.5 space-y-1">
      {entries.map((entry) => (
        <div
          key={entry.key}
          className={entry.multiline ? 'space-y-0.5' : 'flex min-w-0 items-baseline gap-2'}
        >
          <dt className="shrink-0 font-mono text-[11px] text-neutral-400 dark:text-neutral-500">
            {entry.key}
          </dt>
          <dd className="min-w-0 whitespace-pre-wrap break-words text-neutral-600">
            {entry.value}
          </dd>
        </div>
      ))}
    </dl>
  )
}

function DefaultToolCallBlock({
  toolCall,
  defaultOpen = false,
  target: automationTarget,
  extraDetails,
}: ToolCallBlockProps & { target?: string; extraDetails?: ReactNode }) {
  const t = useT()
  const lang = useLang()
  const status = normalizeToolCallStatus(toolCall.status)
  const [open, setOpen] = useWorkDisclosure('tool', toolRecordId(toolCall), defaultOpen)

  const webSearch = useMemo(() => webSearchCardView(toolCall), [toolCall])
  const advisor = useMemo(() => structuredAdvisor(toolCall), [toolCall])
  const mcp = useMemo(() => parseMcpToolCall(toolCall), [toolCall])
  const toolName = advisor ? 'Advisor' : webSearch?.provider ? `Web search · ${webSearch.provider}` : getToolName(t, toolCall)
  const args = useMemo(() => parsedArguments(toolCall), [toolCall])
  const mcpArgEntries = useMemo(
    () => (mcp && !isKivioToolDraft(toolCall) ? mcpArgumentEntries(args) : []),
    [mcp, toolCall, args],
  )
  const raw = toolRawName(toolCall)
  const webSources = webSearch?.citations.length ? webSearch.citations : undefined
  const question = advisor?.question || (raw === 'advisor' ? stringValue(args?.question) : '')
  const searchQuery = webSearch?.queries.join(' · ')
    || (!mcp && ['web_search', 'search_web', 'google_web_search', 'x_search', 'knowledge_search', 'memory_search'].includes(raw)
      ? firstString(args?.query, stringListTarget(args?.queries))
      : '')
  const partialOutput = runningPartialOutput(toolCall)
  const mcpProgress = toolCall.source === 'mcp' ? compactText(partialOutput, 140) : ''
  const argumentSummary = question || searchQuery
  const target = useMemo(
    () => mcpProgress || automationTarget || compactText(argumentSummary, 140) || getToolTarget(t, lang, toolCall),
    [mcpProgress, automationTarget, argumentSummary, t, lang, toolCall],
  )
  const fileMutation = useMemo(() => structuredFileMutation(toolCall), [toolCall])
  const inlineStats = useMemo(
    () => fileMutationInlineStats(toolCall, fileMutation),
    [toolCall, fileMutation],
  )
  // 后端没给 diff（外部 CLI）时才用参数拼伪 diff，二者取其一。
  const edits = useMemo(() => {
    if (mcp) return []
    const name = toolRawName(toolCall)
    return !fileMutation && isFileMutationTool(name) && onDemandToolUri(toolCall) === null ? argEditPairs(name, args) : []
  }, [mcp, toolCall, fileMutation, args])
  const knowledgeHits = useMemo(() => knowledgeSearchHits(toolCall), [toolCall])
  const commandResult = useMemo(
    () => (partialOutput ? null : parseAntigravityCommandOutput(toolCall, raw, shellToolArguments(toolCall, args)?.command ?? args?.command)),
    [partialOutput, toolCall, raw, args],
  )
  const structuredResult = webSources || knowledgeHits || advisor?.advice || commandResult
  const readResult = useMemo(
    () => partialOutput || structuredResult ? null : resultPreviewReader(t, toolCall),
    [partialOutput, structuredResult, t, toolCall],
  )
  const deferred = !readResult && !partialOutput && !structuredResult ? toolCall.deferredToolResult : undefined
  // 文件类工具（Read/Write/Edit）的目标路径：折叠行文件名可点，跳到右侧 dock 查看器预览。
  const previewPath = useMemo(() => {
    if (mcp) return ''
    const raw = toolRawName(toolCall)
    if (!['read', 'read_file', 'write', 'write_file', 'edit', 'edit_file'].includes(raw)) return ''
    if (onDemandToolUri(toolCall) !== null) return ''
    return toolPathArgument(args)
  }, [mcp, toolCall, args])
  // +N -N 徽标点击用的完整 diff：真 diff 优先，外部 CLI 的伪 diff 包一层最小 patch 头。
  const nativeDiff = useMemo(() => fileMutation ? mutationDiffText(fileMutation) : '', [fileMutation])
  const hasDiff = Boolean(nativeDiff || edits.length)
  const openDiff = () => {
    const path = previewPath.replace(/\\/g, '/')
    const header = path ? `--- a/${path}\n+++ b/${path}\n` : ''
    const patch = nativeDiff || `${header}@@ @@\n${argEditDiff(edits)}`
    requestDockDiffPreview({ title: `${toolName} ${target}`.trim(), patch })
  }
  const error = toolCall.error?.trim()
  const hasFileMutationDetails = Boolean(
    fileMutation && (
      fileMutation.files?.length ||
      fileMutation.diff ||
      fileMutation.warnings?.length ||
      fileMutation.diagnostics?.length
    ),
  )
  const otherDetails = Boolean(readResult || deferred || partialOutput || error || hasFileMutationDetails || structuredResult || advisor?.model || extraDetails || edits.length)
  // Arguments may be the sole detail on a stored or still-running tool.
  const soleArgumentPreview = useMemo(() => {
    if (otherDetails) return undefined
    if (mcp) {
      if (mcpArgEntries.length > 0) return undefined
      if (args && Object.keys(args).length === 0) return ''
    }
    return argumentSummary || getArgumentPreview(t, toolCall)
  }, [otherDetails, mcp, mcpArgEntries.length, args, argumentSummary, t, toolCall])
  const hasDetails = otherDetails || mcpArgEntries.length > 0 || Boolean(soleArgumentPreview)
  const canPreview = Boolean((previewPath && target) || (hasDiff && (target || inlineStats)))
  const stats = inlineStats && <InlineDiffStats {...inlineStats} />

  return (
    <div className="not-prose mb-1 min-w-0 text-[12px] leading-5 text-neutral-500">
      <div className="inline-flex max-w-full min-w-0 items-center gap-1.5">
        <button
          type="button"
          disabled={!hasDetails}
          onClick={() => setOpen(!open)}
          aria-expanded={hasDetails ? open : undefined}
          title={mcp ? formatMcpSubtitle(mcp) : undefined}
          data-chat-disclosure={hasDetails || undefined}
          className="inline-flex min-w-0 items-center gap-1.5 rounded-md text-left text-[15px] leading-6 transition-colors enabled:hover:text-neutral-700 disabled:cursor-default"
        >
          <ToolTypeIcon toolCall={toolCall} status={status} />
          <span className="min-w-0 truncate">
            <span className={`font-medium text-neutral-700${status === 'running' ? ' chat-motion-tool-shimmer' : ''}`}>
              {toolName || t.toolCardFallbackName}
            </span>
            {target && !canPreview && <span className="ms-1.5 text-neutral-400 dark:text-neutral-500">{' '}{target}</span>}
          </span>
          {hasDetails && <ChevronDown aria-hidden size={12} className={`shrink-0 text-neutral-400 transition-transform ${open ? 'rotate-180' : ''}`} />}
        </button>
        {canPreview ? (
          <Button
            variant="ghost"
            size="sm"
            className="min-w-0"
            aria-label={`${hasDiff ? t.toolCardOpenDiff : t.chatMsgOpenFile} ${target}`.trim()}
            title={previewPath || target || t.toolCardOpenDiff}
            onClick={hasDiff ? openDiff : () => requestDockPreview(previewPath)}
          >
            {target && <span className="min-w-0 truncate">{target}</span>}
            {stats}
          </Button>
        ) : stats}
      </div>

      {hasDetails && (
        <ChatDisclosureBody open={open}>
          {() => {
            const showStructuredMcpArgs = Boolean(mcp && mcpArgEntries.length > 0)
            const argumentPreview = showStructuredMcpArgs
              ? ''
              : (mcp && args && Object.keys(args).length === 0)
                ? ''
                : (argumentSummary || soleArgumentPreview || getArgumentPreview(t, toolCall))
            const argDiff = edits.length ? argEditDiff(edits) : ''
            return <div className="mt-1.5 ml-1.5 space-y-1.5 border-l border-neutral-900/[0.08] pl-2.5">
              {mcp && (
                <div className="font-mono text-[11px] text-neutral-400 dark:text-neutral-500">
                  {formatMcpSubtitle(mcp)}
                </div>
              )}
              {showStructuredMcpArgs ? (
                <div>
                  <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                    {t.toolCardArgs}
                  </div>
                  <McpArgumentList entries={mcpArgEntries} />
                </div>
              ) : argumentPreview && (
                <div>
                  <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                    {t.toolCardArgs}
                  </div>
                  <div className="whitespace-pre-wrap break-words text-neutral-500">
                    {argumentPreview}
                  </div>
                </div>
              )}
              {advisor?.model && <div className="text-neutral-500">{advisor.model}</div>}
              {commandResult && (
                <div>
                  <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                    {t.toolCardResult}
                  </div>
                  <AntigravityCommandResult view={commandResult} />
                </div>
              )}
              {(partialOutput || advisor?.advice || readResult || deferred) && (
                <div>
                  <div className="text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                    {t.toolCardResult}
                  </div>
                  {partialOutput ? (
                    <StreamingToolOutput output={partialOutput} />
                  ) : advisor?.advice ? (
                    <ChatMarkdown content={advisor.advice} />
                  ) : (
                    <div className="whitespace-pre-wrap break-words text-neutral-500">
                      {deferred
                        ? <HistoricalToolResult key={JSON.stringify(deferred)} reference={deferred} />
                        : readResult?.()}
                    </div>
                  )}
                </div>
              )}
              {webSources && <WebSources citations={webSources} />}
              {knowledgeHits && <KnowledgeHits hits={knowledgeHits} />}
              {extraDetails}
              {fileMutation && hasFileMutationDetails && (
                <FileMutationDetails mutation={fileMutation} />
              )}
              {argDiff && (
                <div className="custom-scrollbar max-h-72 overflow-auto rounded-md border border-neutral-200/80">
                  <pre className="font-mono text-[11px] leading-[1.5]">
                    {argDiff.split('\n').map((line, index) => (
                      <div
                        key={index}
                        className={
                          line.startsWith('+')
                            ? 'bg-emerald-500/10 px-2 text-emerald-800 dark:text-emerald-200'
                            : line.startsWith('-')
                              ? 'bg-red-500/10 px-2 text-red-800 dark:text-red-200'
                              : 'px-2 text-neutral-500'
                        }
                      >
                        {line || ' '}
                      </div>
                    ))}
                  </pre>
                </div>
              )}
              {error && (!commandResult || (error !== commandResult.rawSource.trim() && error !== commandResult.output.trim())) && (
                <div className="whitespace-pre-wrap break-words text-neutral-500">
                  {compactToolError(error)}
                </div>
              )}
            </div>
          }}
        </ChatDisclosureBody>
      )}
    </div>
  )
}

function collectImageReadItems(toolCalls: ToolCallRecord[]): ImageReadItem[] {
  const seen = new Set<string>()
  const items: ImageReadItem[] = []
  for (const toolCall of toolCalls) {
    for (const item of imageReadItems(toolCall)) {
      const key = item.path || item.id || item.dataUrl || item.name
      if (!key || seen.has(key)) continue
      seen.add(key)
      items.push(item)
    }
  }
  return items
}

function ImageReadThumb({ item, conversationId }: { item: ImageReadItem; conversationId?: string | null }) {
  const t = useT()
  const [src, setSrc] = useState<string | null>(item.dataUrl || null)
  const [failed, setFailed] = useState(false)

  useEffect(() => {
    if (item.dataUrl) {
      setSrc(item.dataUrl)
      setFailed(false)
      return
    }
    if (!item.path) {
      setFailed(true)
      return
    }
    let cancelled = false
    setSrc(null)
    setFailed(false)
    void loadAttachmentDataUrl({ type: 'image', path: item.path, name: item.name }, conversationId).then((dataUrl) => {
      if (cancelled) return
      if (dataUrl) setSrc(dataUrl)
      else setFailed(true)
    })
    return () => {
      cancelled = true
    }
  }, [item.dataUrl, item.path, item.name, conversationId])

  if (failed) {
    return (
      <div
        className="flex h-16 w-16 items-center justify-center rounded-lg bg-neutral-100 text-neutral-400"
        title={item.name}
      >
        <ImageOff size={16} strokeWidth={1.8} />
        <span className="sr-only">{t.chatImagePreviewFailed}</span>
      </div>
    )
  }

  if (!src) {
    return <div className="kv-skeleton h-16 w-16 rounded-lg" aria-hidden="true" />
  }

  return (
    <button
      type="button"
      className="h-16 w-16 shrink-0 overflow-hidden rounded-lg bg-neutral-100 p-0"
      title={item.name}
      aria-label={t.chatPreviewImage}
      onClick={() => openChatImageViewer({
        src,
        alt: item.name,
        name: item.name,
        path: item.path || null,
        conversationId,
      })}
    >
      <img src={src} alt="" className="h-full w-full object-cover" loading="lazy" />
    </button>
  )
}

function imageReadStatus(running: boolean, count: number) {
  return `${running ? 'Viewing' : 'Viewed'} ${count} ${count === 1 ? 'image' : 'images'}`
}

export function ImageReadCluster({ toolCalls, conversationId, defaultOpen = false }: { toolCalls: ToolCallRecord[]; conversationId?: string | null; defaultOpen?: boolean }) {
  const [open, setOpen] = useWorkDisclosure('images', toolCalls[0] && toolRecordId(toolCalls[0]), defaultOpen)
  const items = useMemo(() => collectImageReadItems(toolCalls), [toolCalls])
  // Count the same deduplicated images as the thumbnails, not read operations.
  // Historical records without identities can only contribute their reported count.
  const count = items.length + toolCalls.reduce((total, toolCall) =>
    total + (imageReadItems(toolCall).length === 0 ? imageReadCount(toolCall) : 0), 0)
  const running = toolCalls.some((toolCall) => {
    const status = normalizeToolCallStatus(toolCall.status)
    return status === 'running' || status === 'pending'
  })
  const label = imageReadStatus(running, Math.max(1, count))

  return (
    <div className="not-prose mb-1 text-[12px] leading-5 text-neutral-500">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
        data-chat-disclosure
        className="max-w-full min-w-0 inline-flex items-center gap-1.5 rounded-md py-0 text-[15px] leading-6 text-neutral-500 transition-colors hover:text-neutral-700"
      >
        <ToolReadIcon
          className="shrink-0 text-neutral-400 dark:text-neutral-500"
          size={14}
          strokeWidth={1.85}
        />
        <span
          className={`shrink-0 font-medium text-neutral-700${
            running ? ' chat-motion-tool-shimmer' : ''
          }`}
        >
          {label}
        </span>
        <ChevronDown
          className={`shrink-0 text-neutral-400 transition-transform dark:text-neutral-500 ${open ? '' : '-rotate-90'}`}
          size={12}
          strokeWidth={2}
        />
      </button>
      {items.length > 0 && (
        <ChatDisclosureBody open={open}>
          <div className="mt-1.5 flex flex-wrap gap-1.5">
            {items.map((item, index) => (
              <ImageReadThumb key={item.path || item.id || `${item.name}-${index}`} item={item} conversationId={conversationId} />
            ))}
          </div>
        </ChatDisclosureBody>
      )}
    </div>
  )
}

function ToolCallBlockComponent(props: ToolCallBlockProps) {
  const externalAgentId = useContext(ExternalSubagentRuntimeContext)
  const actionReceipt = props.actionReceipt !== undefined ? props.actionReceipt : mcpActionReceipt(props.toolCall)
  if (actionReceipt) return <McpActionReceipt receipt={actionReceipt} />
  const message = messageFromKivioTool(props.toolCall)
  if (message) {
    return <ChatMarkdown content={message} />
  }
  if (isNativeWaitToolCall(props.toolCall) || isExternalChildToolCall(props.toolCall)) return null
  if (isNativeTaskToolCall(props.toolCall)) {
    return <SubagentTimelineEvents toolCall={props.toolCall} conversationId={props.conversationId} />
  }
  if (lifecycleSubagentProvider(props.toolCall, externalAgentId)) {
    return <ExternalSubagentEvents toolCalls={[props.toolCall]} />
  }
  if (isAskUserTool(props.toolCall)) {
    return <AskUserBlock toolCall={props.toolCall} />
  }
  if (isImageReadToolCall(props.toolCall)) {
    return <ImageReadCluster toolCalls={[props.toolCall]} conversationId={props.conversationId} defaultOpen={props.defaultOpen} />
  }
  if (isAutomationRunRecord(props.toolCall)) {
    return <AutomationRunBlock {...props} />
  }
  return <DefaultToolCallBlock {...props} />
}

// memo：折叠某块 / 流式更新时，props 不变的工具块跳过重渲染。
export const ToolCallBlock = memo(ToolCallBlockComponent)
