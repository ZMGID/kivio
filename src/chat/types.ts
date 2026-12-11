// Chat 前端类型定义
import type { CapabilitySupport, ChatSegmentKind, ChatSegmentPhase } from '../generated/chatProtocol'

export type ToolCallStatus =
  | 'pending'
  | 'running'
  | 'success'
  | 'completed'
  | 'error'
  | 'skipped'
  | 'cancelled'

export interface SkillMeta {
  id: string
  name: string
  description: string
  source?: 'builtin' | 'user' | 'external' | string
  path?: string
  recommended_tools?: string[]
  recommendedTools?: string[]
  disable_model_invocation?: boolean
  disableModelInvocation?: boolean
  files?: SkillFileEntry[]
  enabled?: boolean
  triggers?: string[]
  argument_hint?: string | null
  argumentHint?: string | null
  arguments?: string[]
}

export interface SkillFileEntry {
  relative_path?: string
  relativePath?: string
  kind?: string
  size_bytes?: number
  sizeBytes?: number
}

export interface SkillDetail extends SkillMeta {
  content?: string
  body?: string
  frontmatter?: Record<string, unknown>
  updated_at?: number
  updatedAt?: number
}

/** Reference supplied only by a native history window or page. */
export interface DeferredToolResult {
  conversationId: string
  messageId: string
  toolCallId: string
  expectedHash: string
}

export interface ToolCallRecord {
  id: string
  conversationId?: string
  runId?: string
  messageId?: string
  toolCallId?: string
  call_id?: string
  callId?: string
  tool_name?: string
  toolName?: string
  name?: string
  server_id?: string
  serverId?: string
  server_name?: string
  serverName?: string
  source?: string
  status?: ToolCallStatus
  started_at?: number
  startedAt?: number
  completed_at?: number
  completedAt?: number
  duration_ms?: number
  durationMs?: number
  arguments?: unknown
  args?: unknown
  input?: unknown
  argument_preview?: string
  argumentPreview?: string
  argumentsPreview?: string
  result?: unknown
  output?: unknown
  result_preview?: string
  resultPreview?: string
  deferredToolResult?: DeferredToolResult
  error?: string
  round?: number
  sensitive?: boolean
  requires_confirmation?: boolean
  requiresConfirmation?: boolean
  artifacts?: ChatToolArtifact[]
  trace_id?: string | null
  traceId?: string | null
  span_id?: string | null
  spanId?: string | null
  structured_content?: unknown
  structuredContent?: unknown
}

export type AskUserPhase = 'awaiting' | 'answered' | 'skipped' | 'timeout' | 'cancelled'

export interface AskUserOption {
  id: string
  label: string
  description?: string | null
}

export interface AskUserQuestion {
  isSecret?: boolean
  is_secret?: boolean
  id: string
  prompt: string
  /** Historical prompts without this field remain required. */
  required?: boolean
  value_schema?: Record<string, unknown>
  valueSchema?: Record<string, unknown>
  default_value?: string
  defaultValue?: string
  options: AskUserOption[]
  allow_multiple?: boolean
  allowMultiple?: boolean
  allow_custom?: boolean
  allowCustom?: boolean
}

export interface AskUserPromptPayload {
  title?: string | null
  questions: AskUserQuestion[]
}

export interface AskUserAnswer {
  selected_option_ids?: string[]
  selectedOptionIds?: string[]
  custom_text?: string | null
  customText?: string | null
}

export interface AskUserStructuredContent {
  askUser?: {
    phase?: AskUserPhase | string
    title?: string | null
    questions?: AskUserQuestion[]
    answers?: Record<string, AskUserAnswer>
  }
}

export interface ChatToolArtifact {
  id?: string | null
  name: string
  mime_type?: string
  mimeType?: string
  data_url?: string
  dataUrl?: string
  size_bytes?: number | null
  sizeBytes?: number | null
  path?: string | null
  filePath?: string | null
  localPath?: string | null
}

export type ChatMessageSegmentKind = ChatSegmentKind

export type ChatMessageSegmentPhase = ChatSegmentPhase

/** 降级兜底的结构化描述（后端 recovery.rs 产出）。 */
export interface DegradedAnswer {
  /** 稳定标识，前端据此选图标/措辞，不解析文案。 */
  kind:
    | 'provider_unavailable'
    | 'rate_limited'
    | 'context_overflow'
    | 'timeout'
    | 'moderation'
    | 'empty_response'
    | 'output_truncated'
    | 'invalid_image'
    | 'invalid_request'
    | 'unknown'
    | string
  /** 一行人读的失败原因。 */
  reason: string
  /** 供应商返回的原始报错（已剥壳裁剪）——真正能排查的那一句。 */
  detail?: string | null
  /** 纯文本版本，供不渲染卡片的场景回落。 */
  text: string
}

export interface ChatMessageSegment {
  id: string
  kind: ChatMessageSegmentKind
  phase: ChatMessageSegmentPhase
  order: number
  step_number?: number | null
  stepNumber?: number | null
  round?: number | null
  text?: string | null
  tool_call_id?: string | null
  toolCallId?: string | null
}

export type TurnModel = import('../generated/chatProtocol').TurnModel
export type TurnDiffFile = import('../generated/chatProtocol').TurnDiffFile
export type TurnDiffSummary = import('../generated/chatProtocol').TurnDiffSummary

export interface ChatMessage {
  /** Frontend-only placeholder until the sent user message is loaded from storage. */
  optimistic?: true
  delegation_task_id?: string | null
  turn_model?: TurnModel | null
  turn_diff?: TurnDiffSummary | null
  turnDiff?: TurnDiffSummary | null
  id: string
  role: 'user' | 'assistant'
  content: string
  botDirectMessage?: import('../api/botContracts').BotDirectMessageRef | null
  bot_direct_message?: import('../api/botContracts').BotDirectMessageRef | null
  botDirectReplyTo?: string | null
  irc_message?: import('../generated/chatProtocol').SubagentIrcMessage | null
  ircMessage?: import('../generated/chatProtocol').SubagentIrcMessage | null
  attachments?: Attachment[]
  reasoning?: string
  artifacts?: ChatToolArtifact[]
  tool_calls?: ToolCallRecord[]
  toolCalls?: ToolCallRecord[]
  segments?: ChatMessageSegment[]
  agent_plan?: AgentPlanState | null
  agentPlan?: AgentPlanState | null
  api_messages?: unknown[]
  apiMessages?: unknown[]
  model_messages?: unknown[]
  modelMessages?: unknown[]
  active_skill_id?: string | null
  activeSkillId?: string | null
  run_entry?: 'send' | 'regenerate' | string | null
  runEntry?: 'send' | 'regenerate' | string | null
  run_duration_ms?: number | null
  stream_outcome?: 'completed' | 'cancelled' | 'error' | 'interrupted' | string | null
  streamOutcome?: 'completed' | 'cancelled' | 'error' | 'interrupted' | string | null
  /**
   * 降级兜底：模型调用失败、但本轮已有工具结果时由后端填充。
   * 渲染成独立错误卡片 —— 正文 content 不再混入故障文案。
   */
  degraded?: DegradedAnswer | null
  /** Provider 报告的本条回复真实 token 用量（规划/合成/压缩累计）；不报告时缺省。 */
  usage?: MessageUsage | null
  /** 多模型一问多答：同一条 user 消息 fan-out 出的 N 条 assistant 共享同一个 group id；单模型为空。 */
  group_id?: string | null
  groupId?: string | null
  /** 该 assistant 实际所用 provider id（多模型时每条各记自己的；单模型缺省回退会话级）。 */
  provider_id?: string | null
  providerId?: string | null
  /** 该 assistant 实际所用 model（多模型时每条各记自己的；单模型缺省回退会话级）。 */
  model?: string | null
  timestamp: number
}

/** The provider format can change after opening a window. Keep both input
 * conventions, with per-message clamping applied before adding messages. */
export interface ProviderTokenUsage {
  provider_id: string | null
  input_less_cached: number | null
  input_plus_cache_write: number | null
  cached: number | null
  output: number | null
}

export interface MessageUsage {
  /** Latest CLI agent request footprint; distinct from accumulated token consumption. */
  context_tokens?: number | null
  contextTokens?: number | null
  input_tokens?: number | null
  inputTokens?: number | null
  output_tokens?: number | null
  outputTokens?: number | null
  total_tokens?: number | null
  totalTokens?: number | null
  cached_input_tokens?: number | null
  cachedInputTokens?: number | null
  cache_creation_input_tokens?: number | null
  cacheCreationInputTokens?: number | null
  reasoning_tokens?: number | null
  reasoningTokens?: number | null
}

export interface Attachment {
  id: string
  type: 'image' | 'file' | 'video' | 'folder'
  name: string
  path: string
  /**
   * 内存虚拟文本附件（粘贴长文本生成的虚拟 txt）：正文随对话消息持久化，
   * 不生成独立磁盘文件；`path` 以 `memory://` 开头时存在。
   */
  content?: string
}

export interface PendingAttachment {
  id: string
  type: 'image' | 'file' | 'video' | 'folder'
  name: string
  path: string
  sizeBytes?: number
  /**
   * 内存文本附件（粘贴长文本自动生成的虚拟 txt）：正文只存浏览器内存、不落盘。
   * 存在即视为虚拟附件：点击卡片打开编辑弹窗而非系统打开；提交时随消息传给后端。
   */
  content?: string
}

export interface ChatProject {
  id: string
  name: string
  description?: string | null
  color?: string | null
  root_path?: string | null
  rootPath?: string | null
  environment_id?: string | null
  environmentId?: string | null
  repository_identity?: {
    canonicalKey: string
    rootPath?: string | null
    displayName?: string | null
    name?: string | null
    owner?: string | null
    remoteName?: string | null
    remoteUrl?: string | null
    origin?: {
      canonicalKey: string
      remoteUrl?: string | null
      displayName?: string | null
    } | null
  } | null
  repositoryIdentity?: {
    canonicalKey: string
    rootPath?: string | null
    displayName?: string | null
    name?: string | null
    owner?: string | null
    remoteName?: string | null
    remoteUrl?: string | null
    origin?: {
      canonicalKey: string
      remoteUrl?: string | null
      displayName?: string | null
    } | null
  } | null
  created_at: number
  updated_at: number
  createdAt?: number
  updatedAt?: number
}

/** Chat 集(Set)：助手之上的人设分组。不带工作目录，持有系统提示词 + 默认助手。 */
export interface ChatSet {
  id: string
  name: string
  system_prompt?: string
  systemPrompt?: string
  default_assistant_id?: string | null
  defaultAssistantId?: string | null
  color?: string | null
  created_at: number
  updated_at: number
  createdAt?: number
  updatedAt?: number
}

export interface ChatAssistant {
  tool_policy?: 'allowlist' | 'preferences'
  id: string
  name: string
  description?: string
  icon?: string
  color?: string
  source?: 'builtin' | 'user' | 'imported' | string
  system_prompt?: string
  systemPrompt?: string
  provider_id?: string
  providerId?: string
  model?: string
  /** 优先使用的 MCP 服务器 ID。空表示无偏好。 */
  mcp_server_ids?: string[]
  mcpServerIds?: string[]
  /** 优先使用的技能 ID。空表示无偏好。 */
  skill_ids?: string[]
  skillIds?: string[]
  knowledge_base_ids?: string[]
  knowledgeBaseIds?: string[]
  enabled?: boolean
  installed?: boolean
  archived?: boolean
  built_in?: boolean
  builtIn?: boolean
  created_at: number
  updated_at: number
  createdAt?: number
  updatedAt?: number
}

export interface ChatAssistantSnapshot {
  mounted_default_ids?: string[]
  tool_policy?: 'allowlist' | 'preferences'
  id: string
  name: string
  description?: string
  source?: 'builtin' | 'user' | 'imported' | string
  system_prompt?: string
  systemPrompt?: string
  provider_id?: string
  providerId?: string
  model?: string
  mcp_server_ids?: string[]
  mcpServerIds?: string[]
  skill_ids?: string[]
  skillIds?: string[]
  knowledge_base_ids?: string[]
  knowledgeBaseIds?: string[]
}

/** v4 stored allowlists before experts gained knowledge-base preferences. */
export function assistantToolPolicy(expert: ChatAssistantSnapshot): 'allowlist' | 'preferences' {
  return expert.tool_policy ?? (expert.knowledge_base_ids || expert.knowledgeBaseIds ? 'preferences' : 'allowlist')
}

export type ContextUsageStatus =
  | 'normal'
  | 'warning'
  | 'critical'
  | 'compressed'
  | 'stale'
  | 'unknown'
  | string

export interface ContextUsageSegment {
  id: string
  label: string
  estimated_tokens?: number
  estimatedTokens?: number
  chars?: number
  color?: string | null
}

export interface CompactionBoundaryRecord {
  id: string
  source_until_message_id?: string
  sourceUntilMessageId?: string
  display_after_message_id?: string | null
  displayAfterMessageId?: string | null
  token_estimate_before?: number
  tokenEstimateBefore?: number
  token_estimate_after?: number
  tokenEstimateAfter?: number
  summary_content?: string
  summaryContent?: string
  trigger?: 'manual' | 'auto' | 'agent_loop' | string
  created_at?: number
  createdAt?: number
}

export interface ContextClearBoundaryRecord {
  id: string
  source_until_message_id?: string
  sourceUntilMessageId?: string
  created_at?: number
  createdAt?: number
}

export interface ConversationContextSummary {
  id: string
  content: string
  source_message_ids?: string[]
  sourceMessageIds?: string[]
  source_until_message_id?: string
  sourceUntilMessageId?: string
  token_estimate_before?: number
  tokenEstimateBefore?: number
  token_estimate_after?: number
  tokenEstimateAfter?: number
  created_at?: number
  createdAt?: number
  provider_id?: string
  providerId?: string
  model?: string
  stale?: boolean
}

export interface ConversationContextState {
  estimated_input_tokens?: number
  estimatedInputTokens?: number
  context_window_tokens?: number | null
  contextWindowTokens?: number | null
  auto_compact_threshold_tokens?: number | null
  autoCompactThresholdTokens?: number | null
  context_window_estimated?: boolean
  contextWindowEstimated?: boolean
  usage_ratio?: number | null
  usageRatio?: number | null
  status?: ContextUsageStatus
  segments?: ContextUsageSegment[]
  reported_context_tokens?: number | null
  reportedContextTokens?: number | null
  /** Backend measurement order shared by full snapshots and live reports. */
  measurement_seq?: number | null
  measurementSeq?: number | null
  lifecycle_id?: number | null
  lifecycleId?: number | null
  cache_hit_rate?: number | null
  cacheHitRate?: number | null
  last_measured_at?: number
  lastMeasuredAt?: number
  last_compressed_at?: number | null
  lastCompressedAt?: number | null
  compressed_message_count?: number
  compressedMessageCount?: number
  compression_count?: number
  compressionCount?: number
  summary?: ConversationContextSummary | null
  compaction_boundaries?: CompactionBoundaryRecord[]
  compactionBoundaries?: CompactionBoundaryRecord[]
  clear_boundaries?: ContextClearBoundaryRecord[]
  clearBoundaries?: ContextClearBoundaryRecord[]
  warning?: string | null
  warningMessage?: string | null
  context_source?: 'kivio_builtin' | 'external_cli' | string | null
  contextSource?: 'kivio_builtin' | 'external_cli' | string | null
  token_count_source?: 'cli_reported' | 'estimated' | 'provider_context_reported' | string | null
  tokenCountSource?: 'cli_reported' | 'estimated' | 'provider_context_reported' | string | null
  session_input_tokens?: number | null
  sessionInputTokens?: number | null
  session_output_tokens?: number
  sessionOutputTokens?: number
  external_agent_id?: string
  externalAgentId?: string
  external_model?: string
  externalModel?: string
}

export type AgentTodoStatus = 'pending' | 'in_progress' | 'completed' | 'cancelled'

export interface AgentTodoItem {
  id: string
  content: string
  description?: string | null
  status: AgentTodoStatus
  blocks?: string[]
  blocked_by?: string[]
  owner?: string | null
}

export interface AgentTodoState {
  items?: AgentTodoItem[]
  updated_at?: number
  updatedAt?: number
}

export type AgentPlanMode = 'act' | 'plan'
export type AgentPlanStatus = 'empty' | 'draft' | 'approved'

export interface AgentPlanState {
  document?: { id: string; title: string; path: string } | null
  mode?: AgentPlanMode
  status?: AgentPlanStatus
  plan?: string | null
  updated_at?: number
  updatedAt?: number
}

export type { GoalStatus, GoalCriterion, GoalState } from '../api/goalContracts'
import type { GoalState } from '../api/goalContracts'

import type { AgentRuntimeConfig } from '../api/externalCliSettings'
export type { AgentRuntimeConfig } from '../api/externalCliSettings'

/// 一条可从本地 CLI 导入的原生会话。后端 `ImportableSession` 的镜像。
export interface ImportableCliSession {
  agentId: string
  /** 该 CLI 自己的会话 id——续聊时 `--resume` / `session/load` 认的就是这个。 */
  sessionId: string
  title?: string | null
  /** 会话创建时所在的工作目录，必然等于当前项目根（后端已按此过滤）。 */
  cwd: string
  /** 最后活动时间，epoch **毫秒**（注意与 `ChatMessage.timestamp` 的秒不同）。 */
  updatedAt?: number | null
  /** `null` = 来源给不出条数（ACP `session/list` 不返回），界面显示"未知"而不是 0。 */
  messageCount?: number | null
  importHistory: CapabilitySupport
  /** 由导入功能带进来的。 */
  alreadyImported: boolean
  /**
   * 已经有 Kivio 对话绑着这条原生会话时，那条对话的 id。
   *
   * **不等于 `alreadyImported`**：Kivio 自己创建的外部 CLI 对话运行时也会写绑定。
   * 两种都不能再导入（绑定是 1:1 的），但要说不同的话。
   */
  boundConversationId?: string | null
}

export interface CliImportResult {
  success: boolean
  imported: Array<{ agentId: string; sessionId: string; conversationId: string }>
  failures: Array<{ agentId: string; sessionId: string; error: string }>
}

export type { NativeProviderSummary, DetectedExternalAgent } from '../api/externalCliSettings'
export interface ConversationWorktree {
  path: string
  branch: string
}

export type AgentIdentity = (
  | { kind: 'builtin' | 'chat'; provider_id: string }
  | { kind: 'external'; agent_id: string }
) & { name?: string; model?: string }

export interface AgentHandoff {
  after_message_id: string
  from: AgentIdentity
  to: AgentIdentity
}

export interface Conversation {
  agent_handoffs?: AgentHandoff[]
  external_history?: {
    method: 'ProviderHandoff' | 'NativeRewind' | 'Replay'
    through_message_id?: string | null
    delivery: { state: 'Ready' | 'MayHaveSent' }
  } | null
  runtime_locked?: boolean
  id: string
  revision: number
  title: string
  provider_id: string
  model: string
  messages: ChatMessage[]
  /** Renderer-only partial window metadata. Omitted on complete snapshots. */
  history_start?: number
  history_source?: string
  history_total?: number
  history_turn_count?: number
  history_usage?: ProviderTokenUsage[]
  /** Missing half-open interval between a restored reading window and the latest messages. */
  history_gap?: { start: number; end: number }
  /** Only artifacts referenced by loaded messages but defined outside their window. */
  history_artifacts?: ChatToolArtifact[]
  history_directory?: Array<{
    kind: 'turn' | 'compaction' | 'clear'
    id: string
    message_id: string
    message_index: number
    title: string
    answer_preview?: string
  }>
  active_skill_id?: string | null
  activeSkillId?: string | null
  assistant_id?: string | null
  assistantId?: string | null
  assistant_snapshot?: ChatAssistantSnapshot | null
  assistantSnapshot?: ChatAssistantSnapshot | null
  created_at: number
  updated_at: number
  pinned?: boolean
  /** 对话库归档：侧栏默认隐藏 */
  archived?: boolean
  folder?: string
  project_id?: string | null
  projectId?: string | null
  set_id?: string | null
  setId?: string | null
  bot_id?: string | null
  botId?: string | null
  context_state?: ConversationContextState
  contextState?: ConversationContextState
  agent_todo_state?: AgentTodoState
  agentTodoState?: AgentTodoState
  agent_plan_state?: AgentPlanState
  agentPlanState?: AgentPlanState
  goal_state?: GoalState | null
  goalState?: GoalState | null
  agent_runtime?: AgentRuntimeConfig
  agentRuntime?: AgentRuntimeConfig
  knowledge_base_ids?: string[]
  knowledgeBaseIds?: string[]
  force_knowledge_search?: boolean
  forceKnowledgeSearch?: boolean
  additional_directories?: AdditionalDirectory[]
  additionalDirectories?: AdditionalDirectory[]
  /** 新对话选择「新建 worktree」后 agent 读写的独立工作树。 */
  worktree?: ConversationWorktree | null
  thinking_level?: ThinkingLevel | null
  thinkingLevel?: ThinkingLevel | null
  /** 会话级三态联网搜索（任务 07-23）。缺省/null = 跟随全局 nativeTools.webSearch。 */
  web_search_mode?: WebSearchMode | null
  webSearchMode?: WebSearchMode | null
  /** 多模型一问多答（D2）：会话级持久化的多答模型集合（上限 4）。空或单元素 = 单模型现状。 */
  reply_models?: ModelRef[]
  replyModels?: ModelRef[]
  /** 多答组「选中条」（D5）：group_id → 被采纳进下一轮历史的 assistant message id。无记录取该组第一条。 */
  group_selections?: Record<string, string>
  groupSelections?: Record<string, string>
  /** 对话分支来源（方案 B）：本对话由某对话某消息处分叉而来。 */
  forked_from?: ForkOrigin | null
  forkedFrom?: ForkOrigin | null
  environment_id?: string | null
  environmentId?: string | null
  link_origin?: ConversationLinkOrigin | null
  linkOrigin?: ConversationLinkOrigin | null
  moved_to?: ConversationMovedTo | null
  movedTo?: ConversationMovedTo | null
  moved_from?: ConversationMovedFrom | null
  movedFrom?: ConversationMovedFrom | null
}

export interface ConversationLinkOrigin {
  linkId: string
  environmentId?: string | null
  label: string
  access: string
  fenced: boolean
}

export interface ConversationMovedTo {
  handoffId: string
  movedToEnvironmentId: string
  movedToLabel: string
  movedToThreadId: string
  movedAt: number | string
}

export interface ConversationMovedFrom {
  handoffId: string
  sourceEnvironmentId: string
  sourceLabel: string
  sourceThreadId: string
  movedAt: number | string
}

/** 对话分支来源快照（方案 B）。 */
export interface ForkOrigin {
  display_after_message_id?: string | null
  conversation_id?: string
  conversationId?: string
  message_id?: string
  messageId?: string
  title: string
}

export interface AdditionalDirectory {
  path: string
  name?: string | null
}

export const MAX_ADDITIONAL_DIRECTORIES = 8

/** 一次回答所用的 (provider, model) 引用。多模型一问多答的会话级模型集元素。 */
export interface ModelRef {
  provider_id: string
  model: string
}

export type ThinkingLevel = 'off' | 'low' | 'medium' | 'high' | 'xhigh' | 'max'

/** 会话级三态联网搜索模式（任务 07-23）。off=不联网；builtin=模型原生内置搜索；third_party=search_web 工具。 */
export type WebSearchMode = 'off' | 'builtin' | 'third_party'

export interface ConversationListItem {
  id: string
  triage?: { settled: boolean; unread: boolean; snoozed_until: number | null }
  revision?: number
  title: string
  preview: string
  provider_id: string
  model: string
  message_count: number
  created_at: number
  updated_at: number
  pinned?: boolean
  archived?: boolean
  folder?: string
  project_id?: string | null
  projectId?: string | null
  set_id?: string | null
  setId?: string | null
  bot_id?: string | null
  botId?: string | null
  assistant_id?: string | null
  assistantId?: string | null
  assistant_name?: string | null
  assistantName?: string | null
  agent_runtime?: AgentRuntimeConfig
  agentRuntime?: AgentRuntimeConfig
  forked_from?: ForkOrigin | null
  forkedFrom?: ForkOrigin | null
  worktree?: ConversationWorktree | null
  environment_id?: string | null
  environmentId?: string | null
  link_origin?: ConversationLinkOrigin | null
  linkOrigin?: ConversationLinkOrigin | null
  moved_to?: ConversationMovedTo | null
  movedTo?: ConversationMovedTo | null
  moved_from?: ConversationMovedFrom | null
  movedFrom?: ConversationMovedFrom | null
}

/** 全局搜索命中：列表项 + 首个匹配位置（后端 flatten 序列化）。 */
export type ConversationSearchScope =
  | { kind: 'ids' | 'sets'; ids: string[] }
  | { kind: 'pinned' }
  | { kind: 'bots'; home_ids: string[] }
  | { kind: 'projects'; project_ids: string[] }
  | { kind: 'project'; id: string; name: string }

export interface ConversationSearchHit extends ConversationListItem {
  match_field?: string
  matchField?: string
  match_role?: string | null
  matchRole?: string | null
  match_message_id?: string | null
  matchMessageId?: string | null
  match_snippet?: string | null
  matchSnippet?: string | null
}

/** 对话库书架 / 筛选维度 */
export type ConversationLibraryShelf =
  | 'all'
  | 'starred'
  | 'uncategorized'
  | 'recent7d'
  | 'archived'

export type ConversationLibrarySort = 'updated' | 'created' | 'title' | 'messages'
export type ConversationLibraryOrder = 'asc' | 'desc'

export interface ConversationLibraryQuery {
  offset?: number
  limit?: number
  sort?: ConversationLibrarySort
  order?: ConversationLibraryOrder
  q?: string
  fullText?: boolean
  shelf?: ConversationLibraryShelf
  projectId?: string | null
  setId?: string | null
  assistantId?: string | null
  providerId?: string | null
  runtimeKind?: 'builtin' | 'external' | null
}

export interface ConversationLibraryPage {
  items: ConversationSearchHit[]
  total: number
}

export type ChatUserProfile = {
  displayName: string
  avatarUrl: string
}

/** Outcome of a manual compaction; cancellation consumes its queue entry. */
export type ContextCompactionResult =
  | { status: 'completed'; conversation: Conversation }
  | { status: 'skipped' }
  | { status: 'cancelled' }
  | { status: 'failed' }
