import { requestDockPreview } from './dock/dockPreview'
import { Fragment, memo, useCallback, useContext, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactElement, type ReactNode } from 'react'
import {
  AlertCircle,
  ArrowUpRight,
  Check,
  ChevronRight,
  Copy,
  GitBranch,
  ListChecks,
  Play,
  RotateCcw,
  Terminal,
} from 'lucide-react'
import { FileIcon } from '../components/FileIcon'
import { SkillIcon } from '../settings/public/icons'
import { isSourceCodeFile } from '../components/fileIconVisual'
import {
  findComposerFileMentions,
  findInlineCommandOrSkillTokens,
  type ParsedInlineFileRef,
} from './slashCommands'
import { Button, IconButton } from '../components/Button'
import { useLang, useT, type I18n } from '../components/i18n'
import { notifyError } from '../components/appNoticeStore'
import { api } from '../api/tauri'
import {
  botDirectMessageRef,
  isBotKickoffMessage,
  parseBotAvatarValue,
  parseBotDirectPromptHeader,
  parseBotDirectPromptMessageId,
  parseBotSystemTurnMessage,
  type ParsedBotSystemTurn,
} from '../api/botContracts'
import { BotAvatar } from './bots/BotAvatar'
import { isVeryLightHex } from './bots/botAvatarUtils'
import { BotDirectHistoryContext } from './bots/botDirectHistoryContext'
import { findBotMentions, resolveBotByRef, resolveBotInkColor, useBotsSnapshot } from './bots/botsStore'
import { findPluginMentions, useComposerPlugins, type ComposerPluginItem } from './composerPluginsStore'
import { PluginEntityIcon } from './PluginEntityIcon'
import { record } from '../api/subagents'
import { copyToClipboard } from '../utils/clipboard'
import { messageBodySegments } from './messageBody'
import { AssistantMessageMeta } from './AssistantMessageMeta'
import { TurnChangesCard } from './TurnChangesCard'
import { resolveTurnChanges } from './turnChanges'
import { ChatAttachments } from './ChatAttachments'
import { ChatDotGridBackground } from './ChatDotGridBackground'
import { ChatMarkdown, type ChatMarkdownOutlineSource, type MarkdownOutlineSourceUpdate } from './ChatMarkdown'
import { HtmlFrame } from './HtmlFrame'
import { McpAppFrame } from './McpAppFrame'
import { MessagePromptSenderContext } from './messagePromptSender'
import { GeneratedFileArtifacts } from './GeneratedFileArtifacts'
import { MarkdownStreamingContext } from './markdownStreaming'
import { LiveRevealContext } from './streamReveal'
import { artifactId, artifactPresentationFromToolCall, htmlRenderReferenceFromToolCall, isPresentationToolCall, isVisiblePresentation, kivioMessageReceiptId, mcpAppReferenceFromToolCall, messageFromKivioTool } from './artifactPresentation'
import { referencedArtifactIds } from './artifactReferences'
import { hasAgentPlanText } from './agentPlan'
import { artifactDataUrl, isImageArtifact } from './artifacts'
import { loadAttachmentDataUrl } from './attachmentPreview'
import { openChatImageViewer } from './imageViewer'
import { ChatInlineImage, CHAT_IMAGE_TILE_MAX_PX } from './ChatInlineImage'
import { ReasoningBlock } from './ReasoningBlock'
import { getSettledMarkdownOutline } from './settledMarkdownCache'
import { outlineItemsForSource } from './markdownHeadingOutline'
import { useWorkDisclosureChoice, WorkDisclosureScope } from './workDisclosure'
import { WorkTimelineWindow } from './WorkTimelineWindow'
import type { ChatReadingBlock } from './chatReadingPosition'
import { ChatDisclosureBody } from './ChatDisclosureBody'
import { SubagentLifecycleEvent, ExternalSubagentEvents } from './SubagentTimelineEvents'
import { asRemoteSubagentMember, asSubagentMember, delegationForMessage, DelegationProjectionContext, OpenDelegatedConversation } from './delegation'
import { SharedSubagentGroup } from './SharedSubagentGroup'
import { DelegationCompletion } from './DelegationConversationStatus'
import { BotDirectReceiptOwners, directMessageReceipt, mcpActionReceipt, supersededBotCallErrors, type BotWorkReplyReceiptData, type McpActionReceiptData } from './mcpActionReceipts'
import { BotWorkReplyReceipt } from './McpActionReceipt'
import { BotDirectReceipt } from './bots/BotDirectHistory'
import { ModelIcon } from '../components/ModelIcon'
import { ToolCallBlock, ToolCallCluster, ImageReadCluster } from './ToolCallBlock'
import { ToolCallErrorBoundary } from './ToolCallErrorBoundary'
import type { AgentPlanState, ChatMessage, ChatMessageSegment, ChatToolArtifact, ModelRef, ToolCallRecord } from './types'
import { ExternalSubagentRuntimeContext, normalizeStoppedExternalSubagent } from './externalSubagentMember'
import { asyncReplyDisplayText } from './asyncQuestionReply'
import { buildCitationMap, citationMapsEqual, type CitationKey, type CitationView } from './citations'
import {
  antigravitySchedule,
  canonicalToolName,
  clusterToolCallsForDisplay,
  formatWorkDuration,
  groupTimelineSegments,
  lifecycleSubagentProvider,
  isImageReadToolCall,
  isNativeTaskToolCall,
  isNativeIrcToolCall,
  isNativeWaitToolCall,
  isExternalChildToolCall,
  isSubagentTimelineSegment,
  isUserFollowUpToolCall,
  isUserSteerToolCall,
  positionSubagentTimeline,
  segmentToolCallId,
  summarizeToolGroup,
  toolRecordId,
  toolRecordRawName,
  userFollowUpText,
  userSteerText,
} from './segments'
import type { TimelineGroupItem } from './segments'
import { hasAskUserStructuredContent, isAskUserToolName } from './askUserTools'
import { normalizeToolCallStatus } from './toolStatus'

const DIRECT_IMAGE_GENERATION_PENDING = '[[KIVIO_DIRECT_IMAGE_GENERATION_PENDING]]'
const EMPTY_TOOL_CALLS: ToolCallRecord[] = []
// 「刚发出」的判定窗口：消息创建后这么久内挂载的用户气泡播放发送入场。
const SENT_ENTRANCE_WINDOW_S = 3

// 模块级稳定引用：内联箭头每次渲染新建会打穿 ChatMarkdown 的 memo（导致公式重渲）。
const handleChatImageClick = (src: string, alt: string, name?: string) =>
  openChatImageViewer({ src, alt, name })

export type TurnWorkDisclosure = {
  showHeader: boolean
  active: boolean
  open: boolean
  foldAnswer: boolean
  onOpenChange: (open: boolean) => void
  reveal: () => void
}

interface MessageBubbleProps {
  readOnly?: boolean
  message: ChatMessage
  conversationId?: string | null
  conversationArtifactsById?: ReadonlyMap<string, ChatToolArtifact>
  tokensPerSec?: number
  estimatedWorkDurationMs?: number
  reasoningDurationMs?: number | null
  reasoningDurationMsBySegmentId?: Record<string, number>
  /** 思维链正在流式写入 */
  reasoningStreaming?: boolean
  /** 这条消息整体是否在流式生成中（仅 streaming-assistant bubble 为 true） */
  messageStreaming?: boolean
  cliConnectingAgent?: string
  animateEntrance?: boolean
  readingAnchor?: ChatReadingBlock
  revealReasoning?: number
  /**
   * MarkdownStreamingContext 的值（默认跟 messageStreaming）。它不再决定 Streamdown 的
   * 模式 / key（整条消息终身 streaming 模式，见 ChatMarkdown），只管「出字中」的内容策略：
   * mermaid 显示源码还是出图、重内容岛是否 eager、高亮缓存只读。live 行在 settle 冻结帧会把
   * messageStreaming 置 false（停 shimmer / 入场动画）但把这个值留为 true，让上述变化只在
   * 落库 twin 首挂时发生一次。
   */
  markdownStreaming?: boolean
  turnWork?: TurnWorkDisclosure
  /** R8（多模型一问多答）：本条 user 消息这一问发给了哪些模型；多模型时渲染在气泡顶部。 */
  sentModels?: { providerId: string | null; model: string | null }[]
  onUpdateMessage?: (messageId: string, content: string) => Promise<void>
  onRegenerateMessage?: (messageId: string, newContent?: string) => Promise<void>
  onReplyWithModel?: (messageId: string, providerId: string, model: string) => Promise<void>
  replyOccupiedModels?: ModelRef[]
  onForkMessage?: (messageId: string) => Promise<void>
  /** 一键 rewind：截掉这条提问及其之后的消息，原文回输入框（仅 user 气泡）。 */
  onRewindMessage?: (messageId: string) => Promise<void>
  onDeleteMessage?: (messageId: string) => Promise<void>
  onSaveMessageToNote?: (messageId: string) => Promise<boolean>
  agentPlanOverride?: AgentPlanState | null
  onExecuteAgentPlan?: (messageId: string) => Promise<void> | void
  /** 仅当该 user 消息位于时间线最末尾且尚无后续回复时为 true（用于区分 Bot 首轮建档态）。 */
  isTrailingUserTurn?: boolean
  conversationStreaming?: boolean
  /** 仅已落库助手消息注册标题来源；live 行必须保持目录静默到 twin 提交。 */
  outlineEligible?: boolean
  onOutlineSourceChange?: (update: MarkdownOutlineSourceUpdate) => void
  /** 沙箱 HTML 页面或 MCP App 通过 sendPrompt / ui/message 发回当前对话时的唯一入口。 */
  onSendPrompt?: (prompt: string) => void
  autoWorkReply?: BotWorkReplyReceiptData
}

function markdownImageSources(content: string): Set<string> {
  const sources = new Set<string>()
  for (const match of content.matchAll(/!\[[^\]]*]\(([^)\s]+)(?:\s+"[^"]*")?\)/g)) {
    sources.add(match[1].trim().toLowerCase())
  }
  return sources
}

function artifactDisplayKey(name: string): string {
  try {
    return decodeURIComponent(name).trim().replace(/^\.?\//, '').replace(/\\/g, '/').toLowerCase()
  } catch {
    return name.trim().replace(/^\.?\//, '').replace(/\\/g, '/').toLowerCase()
  }
}

function artifactIsReferenced(
  content: string,
  sources: ReadonlySet<string>,
  artifact: ChatToolArtifact,
): boolean {
  if (sources.size === 0) return false
  const dataUrl = artifactDataUrl(artifact)
  if (dataUrl && content.includes(dataUrl)) return true
  const name = artifactDisplayKey(artifact.name)
  const basename = name.split('/').filter(Boolean).pop() ?? name
  for (const source of sources) {
    const normalizedSource = artifactDisplayKey(source)
    if (normalizedSource === name || normalizedSource === basename
      || (artifact.path && normalizedSource === artifactDisplayKey(artifact.path))) {
      return true
    }
  }
  return false
}

// Codex and Cursor return the saved image path as the successful tool result.
// Derive the gallery from that persisted result so older replies work on reopen.
function cliGeneratedImages(toolCalls: ToolCallRecord[], stored: ChatToolArtifact[]): ChatToolArtifact[] {
  const seen = new Set(stored.map(artifact => artifact.path))
  const images: ChatToolArtifact[] = []
  for (const tool of toolCalls) {
    if (tool.source !== 'external_cli' || toolRecordRawName(tool) !== 'image_generation'
      || normalizeToolCallStatus(tool.status) !== 'completed' || tool.sensitive) continue
    const path = (tool.result_preview ?? tool.resultPreview)?.trim()
    if (!path || !/^(?:[A-Za-z]:[\\/]|\/(?!\/))/.test(path) || /[\r\n\0]/.test(path) || seen.has(path)) continue
    const image = { path, name: path.replace(/^.*[\\/]/, '') }
    if (!isImageArtifact(image)) continue
    images.push(image)
    seen.add(path)
  }
  return images
}

/** MCP 默认名 mcp-image-*.png 是技术附件 id，不适合当用户可读标题。 */
function isTechnicalMcpImageName(name: string | undefined | null): boolean {
  if (!name) return false
  return /^mcp-image-[\w.-]+\.(png|jpe?g|gif|webp)$/i.test(name.trim())
}

function artifactCaption(artifact: ChatToolArtifact, index: number, total: number, t: I18n): string | null {
  const name = (artifact.name ?? '').trim()
  if (!name) return null
  if (isTechnicalMcpImageName(name)) {
    // 多张时显示「截图 1/3」，单张只写「截图」
    return total > 1
      ? t.chatMsgScreenshotOf.replace('{index}', String(index + 1)).replace('{total}', String(total))
      : t.chatMsgScreenshot
  }
  return name
}

function ArtifactImage({
  artifact,
  conversationId,
  caption,
}: {
  artifact: ChatToolArtifact
  conversationId?: string | null
  caption?: string | null
}) {
  const inline = artifactDataUrl(artifact)
  const path = (artifact.path ?? '').trim()
  // 列表使用已落盘的真实缩略图；查看器按需读取原图。
  const [src, setSrc] = useState<string>(inline)

  useEffect(() => {
    let cancelled = false
    if (inline) {
      setSrc(inline)
      return
    }
    if (path) {
      void loadAttachmentDataUrl({ path, name: artifact.name, type: 'image' }, conversationId, true).then((loaded) => {
        if (!cancelled && loaded) setSrc(loaded)
      })
      return () => {
        cancelled = true
      }
    }
    setSrc('')
    return () => {
      cancelled = true
    }
  }, [inline, path, artifact.name, conversationId])

  if (!src) return null
  const name = artifact.name || 'Generated image'
  const label = caption === undefined ? name : caption
  const openViewer = () =>
    openChatImageViewer({
      src,
      alt: label || name,
      name: artifact.name,
      path: artifact.path,
      conversationId,
    })
  return (
    <figure className="m-0 min-w-0 max-w-full shrink-0">
      <ChatInlineImage
        src={src}
        alt={label || name}
        name={artifact.name}
        path={artifact.path ?? artifact.filePath ?? artifact.localPath}
        conversationId={conversationId}
        onOpenViewer={openViewer}
      />
      {label ? (
        <figcaption
          className="mt-1 truncate text-[11px] text-neutral-400 dark:text-neutral-500"
          style={{ maxWidth: CHAT_IMAGE_TILE_MAX_PX }}
        >
          {label}
        </figcaption>
      ) : null}
    </figure>
  )
}

/**
 * 答案下方图片画廊：
 * - 消息级 artifacts 优先（明确交付物）
 * - 工具产生的截图只保留「最后一轮」有图的 tool calls，避免 3 轮×3 页堆出 9 张同名小图
 */
function selectGalleryImageArtifacts(
  messageArtifacts: ChatToolArtifact[],
  toolCalls: ToolCallRecord[],
  contentForRefs: string | (() => string),
): ChatToolArtifact[] {
  const messageImages = messageArtifacts.filter(isImageArtifact)
  let resolvedContent: string | null = null
  const content = () => (resolvedContent ??= typeof contentForRefs === 'function' ? contentForRefs() : contentForRefs)
  let cachedSources: ReadonlySet<string> | null = null
  const sources = () => (cachedSources ??= markdownImageSources(content()))
  const notReferenced = (a: ChatToolArtifact) =>
    isImageArtifact(a) && !artifactIsReferenced(content(), sources(), a)

  if (messageImages.length > 0) {
    const fromMessage = messageImages.filter(notReferenced)
    if (fromMessage.length > 0) return fromMessage
  }

  // 找最后一个产生图片的 round，只展示该轮（通常是最终 screenshot 验收）
  let lastImageRound: number | null = null
  for (const tc of toolCalls) {
    if (isImageReadToolCall(tc)) continue
    const hasImg = (tc.artifacts ?? []).some(isImageArtifact)
    if (!hasImg) continue
    const r = tc.round ?? 0
    if (lastImageRound == null || r >= lastImageRound) lastImageRound = r
  }
  if (lastImageRound == null) return []

  const fromLastRound: ChatToolArtifact[] = []
  for (const tc of toolCalls) {
    if (isImageReadToolCall(tc)) continue
    const r = tc.round ?? 0
    if (r !== lastImageRound) continue
    for (const a of tc.artifacts ?? []) {
      if (notReferenced(a)) fromLastRound.push(a)
    }
  }
  return fromLastRound
}

function GeneratedImageArtifacts({
  artifacts,
  conversationId,
}: {
  artifacts: ChatToolArtifact[]
  conversationId?: string | null
}) {
  const t = useT()
  const imageArtifacts = artifacts.filter(isImageArtifact)
  if (imageArtifacts.length === 0) return null
  const total = imageArtifacts.length

  return (
    <div className="mt-3 flex min-w-0 max-w-full flex-wrap content-start gap-2">
      {imageArtifacts.map((artifact, index) => (
        <ArtifactImage
          key={`${artifact.path || artifact.name || 'img'}-${index}`}
          artifact={artifact}
          conversationId={conversationId}
          caption={artifactCaption(artifact, index, total, t)}
        />
      ))}
    </div>
  )
}

function ToolPresentationBlock({
  toolCall,
  artifacts,
  conversationId,
  excludedArtifactIds,
}: {
  toolCall: ToolCallRecord
  artifacts: ChatToolArtifact[]
  conversationId?: string | null
  excludedArtifactIds?: ReadonlySet<string>
}) {
  const t = useT()
  const onSendPrompt = useContext(MessagePromptSenderContext)
  const structured = toolCall.structured_content ?? toolCall.structuredContent
  if (structured && typeof structured === 'object' && 'type' in structured && structured.type === 'html_render') {
    const reference = htmlRenderReferenceFromToolCall(toolCall)
    if (!reference || !conversationId) return null
    const src = api.htmlRenderUrl(conversationId, reference.attachmentId)
    if (!src) return null
    return <HtmlFrame key={src} published src={src} title={reference.title} initialHeight={reference.height}
      onSendPrompt={onSendPrompt}
      onOpenInBrowser={(themeCss) => void api.openHtmlRender(conversationId, reference.attachmentId, themeCss)
        .catch((error) => notifyError(`${t.chatMsgOpenPageFailed}${String(error)}`))}
      fallback={<div className="my-3 text-[13px] text-[var(--text-muted)]" role="status">{t.chatMsgPageUnavailable}</div>} />
  }
  const mcpApp = mcpAppReferenceFromToolCall(toolCall)
  if (mcpApp && conversationId && toolCall.id) {
    return (
      <McpAppFrame
        key={`${conversationId}:${toolCall.id}:${mcpApp.serverId}:${mcpApp.resourceUri}`}
        reference={mcpApp}
        conversationId={conversationId}
        toolCallId={toolCall.toolCallId ?? toolCall.call_id ?? toolCall.callId ?? toolCall.id}
        originToolCallId={toolCall.id}
        toolArguments={toolCall.arguments ?? toolCall.args ?? toolCall.input}
        onSendPrompt={onSendPrompt}
        fallback={(
          <ToolCallErrorBoundary>
            <ToolCallBlock toolCall={toolCall} conversationId={conversationId} />
          </ToolCallErrorBoundary>
        )}
      />
    )
  }
  const presentation = artifactPresentationFromToolCall(toolCall)
  if (!presentation) {
    return (
      <ToolCallErrorBoundary>
        <ToolCallBlock toolCall={toolCall} conversationId={conversationId} />
      </ToolCallErrorBoundary>
    )
  }
  const artifactById = new Map(
    artifacts
      .map((artifact) => [artifactId(artifact), artifact] as const)
      .filter(([id]) => Boolean(id)),
  )
  const selectedIds = presentation.artifactIds.filter(id => !excludedArtifactIds?.has(id))
  const selected = selectedIds
    .map((id) => artifactById.get(id))
    .filter((artifact): artifact is ChatToolArtifact => Boolean(artifact))
  const missingCount = selectedIds.length - selected.length
  if (presentation.artifactIds.length === 0) {
    return (
      <ToolCallErrorBoundary>
        <ToolCallBlock toolCall={toolCall} conversationId={conversationId} />
      </ToolCallErrorBoundary>
    )
  }

  if (!selectedIds.length) return null
  if (presentation.mode === 'prepare') {
    return <details className="not-prose my-1 text-xs text-neutral-500">
      <summary className="cursor-pointer">{t.chatMsgFilesPrepared.replace('{n}', String(selectedIds.length))}</summary>
      <GeneratedFileArtifacts artifacts={selected} includeImages conversationId={conversationId} />
      {missingCount > 0 && <span>{t.chatMsgFilesUnavailable.replace('{n}', String(missingCount))}</span>}
    </details>
  }

  return (
    <section aria-label={t.chatMsgPresentedFiles} className="not-prose my-2">
      {presentation.caption ? (
        <div className="mb-2 text-[13px] leading-5 text-neutral-600">
          {presentation.caption}
        </div>
      ) : null}
      <GeneratedImageArtifacts artifacts={selected} conversationId={conversationId} />
      <GeneratedFileArtifacts artifacts={selected} conversationId={conversationId} />
      {missingCount > 0 ? (
        <div className="mt-2 inline-flex items-center gap-1.5 text-[12px] text-neutral-400 dark:text-neutral-500">
          <AlertCircle size={12} strokeWidth={1.9} />
          <span>{t.chatMsgFilesUnavailable.replace('{n}', String(missingCount))}</span>
        </div>
      ) : null}
    </section>
  )
}

function ImageGenerationPending() {
  const t = useT()
  return (
    <section aria-label={t.chatMsgImageGenerating} className="image-generation-pending">
      <div className="mb-3">
        <div className="flex items-center gap-2 text-[14px] font-medium leading-5 text-neutral-700">
          <span className="image-generation-pending-indicator" aria-hidden="true" />
          <span>{t.chatMsgImageGeneratingTitle}</span>
        </div>
        <div className="mt-1 pl-4 text-[12px] leading-5 text-neutral-400 dark:text-neutral-500">
          {t.chatMsgImageGeneratingHint}
        </div>
      </div>
      <div className="image-generation-pending-frame" aria-hidden="true">
        <ChatDotGridBackground />
      </div>
    </section>
  )
}

function AgentPlanAction({
  messageId,
  planState,
  disabled,
  onExecute,
}: {
  messageId: string
  planState?: AgentPlanState | null
  disabled?: boolean
  onExecute?: (messageId: string) => Promise<void> | void
}) {
  const t = useT()
  const document = planState?.document
  if (!document && !hasAgentPlanText(planState?.plan)) return null
  return (
    <div className="not-prose mt-3 border-l-2 border-emerald-400/70 pl-3 text-[12px] leading-5 text-neutral-500 dark:border-emerald-500/60">
      <div className="flex min-w-0 items-center gap-2">
        <ListChecks size={14} className="shrink-0 text-emerald-600" />
        {document ? (
          <button className="min-w-0 flex-1 truncate text-left hover:underline" title={document.path} onClick={() => requestDockPreview(document.path)}>
            {document.title}.md
          </button>
        ) : <span className="min-w-0 flex-1 truncate">{t.chatMsgPlanDraft}</span>}
        {document && <Button variant="ghost" size="sm" onClick={() => {
          void api.openGeneratedArtifact(document.path).catch((error: unknown) => {
            console.error('[chat] could not open plan document', error)
            notifyError(t.chatMsgFileOpenFailed)
          })
        }}>{t.chatMsgPlanOpenEditor}</Button>}
        {onExecute && <Button variant="primary" size="sm" onClick={() => void onExecute(messageId)} disabled={disabled} aria-label={t.chatMsgPlanExecute}>
          <Play size={12} strokeWidth={2.2} fill="currentColor" />
          {document ? t.chatMsgPlanExecuteCurrent : t.chatMsgPlanExecute}
        </Button>}
      </div>
    </div>
  )
}

function segmentText(segment: ChatMessageSegment): string {
  return segment.text ?? ''
}

function MissingToolSegment({ toolCallId }: { toolCallId: string }) {
  const t = useT()
  return (
    <div className="not-prose mb-2 inline-flex max-w-full items-center gap-1.5 rounded-md py-0.5 text-[12px] leading-5 text-neutral-400 dark:text-neutral-500">
      <AlertCircle size={12} strokeWidth={1.9} className="shrink-0" />
      <span className="truncate">{t.chatMsgToolRecordMissing}{toolCallId ? ` · ${toolCallId}` : ''}</span>
    </div>
  )
}

/**
 * 用户在生成中插进来的那句话（「立刻引导」）。它不是一次工具调用，所以不套工具卡的外壳 ——
 * 渲染成一条右对齐的小气泡，读起来就是「我在这里插了一句」，与时间线上下文的因果关系对得上。
 */
function UserSteerSegment({ toolCall }: { toolCall: ToolCallRecord }) {
  const text = isUserFollowUpToolCall(toolCall) ? userFollowUpText(toolCall) : userSteerText(toolCall)
  if (!text.trim()) return null
  return <MessageBubble message={{
    id: toolRecordId(toolCall), role: 'user', content: text, timestamp: 0,
  }} />
}

function isUserInjectedToolCall(toolCall: ToolCallRecord): boolean {
  return isUserSteerToolCall(toolCall) || isUserFollowUpToolCall(toolCall)
}

function ClusteredToolCalls({
  toolCalls,
  actionReceipts,
  artifacts,
  conversationId,
  itemClassName,
}: {
  toolCalls: ToolCallRecord[]
  actionReceipts: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null>
  artifacts: ChatToolArtifact[]
  conversationId?: string | null
  itemClassName?: string
}) {
  return (
    <>
      {clusterToolCallsForDisplay(toolCalls).map((item, index) => {
        if (item.type === 'imageRead') {
          const key = item.toolCalls.map((toolCall) => toolRecordId(toolCall)).filter(Boolean).join('-')
            || `image-read-${index}`
          return (
            <div key={key} className={itemClassName}>
              <ToolCallErrorBoundary>
                <ImageReadCluster toolCalls={item.toolCalls} conversationId={conversationId} />
              </ToolCallErrorBoundary>
            </div>
          )
        }
        const toolCall = item.toolCall
        const key = toolRecordId(toolCall) || `tool-${index}`
        return (
          <div key={key} className={itemClassName}>
            {isUserInjectedToolCall(toolCall) ? (
              <UserSteerSegment toolCall={toolCall} />
            ) : isPresentationToolCall(toolCall) ? (
              <ToolPresentationBlock
                toolCall={toolCall}
                artifacts={artifacts}
                conversationId={conversationId}
              />
            ) : (
              <ToolCallErrorBoundary>
                <ToolCallBlock toolCall={toolCall} conversationId={conversationId} actionReceipt={actionReceipts.get(toolCall)} />
              </ToolCallErrorBoundary>
            )}
          </div>
        )
      })}
    </>
  )
}

function TimelineToolSegment({
  segment,
  toolCall,
  actionReceipt,
  artifacts,
  conversationId,
  excludedArtifactIds,
}: {
  segment: ChatMessageSegment
  toolCall?: ToolCallRecord
  actionReceipt?: McpActionReceiptData | null
  artifacts: ChatToolArtifact[]
  conversationId?: string | null
  excludedArtifactIds?: ReadonlySet<string>
}) {
  const toolCallId = segmentToolCallId(segment)
  if (!toolCall) {
    return <MissingToolSegment toolCallId={toolCallId} />
  }
  if (isUserInjectedToolCall(toolCall)) {
    return <UserSteerSegment toolCall={toolCall} />
  }
  if (isPresentationToolCall(toolCall)) {
    return (
      <ToolPresentationBlock
        toolCall={toolCall}
        artifacts={artifacts}
        conversationId={conversationId}
        excludedArtifactIds={excludedArtifactIds}
      />
    )
  }
  return (
    <ToolCallErrorBoundary>
      <ToolCallBlock toolCall={toolCall} conversationId={conversationId} actionReceipt={actionReceipt} />
    </ToolCallErrorBoundary>
  )
}

const TimelineTextSegment = memo(function TimelineTextSegment({
  segment,
  artifacts,
  citations,
  conversationId,
  outlineOwnerMessageId,
  outlineSourceId,
  onOutlineSourceChange,
  settled = false,
}: {
  segment: ChatMessageSegment
  artifacts: ChatToolArtifact[]
  citations?: Map<CitationKey, CitationView>
  conversationId?: string | null
  outlineOwnerMessageId?: string
  outlineSourceId?: string
  onOutlineSourceChange?: (update: MarkdownOutlineSourceUpdate) => void
  settled?: boolean
}) {
  const onSendPrompt = useContext(MessagePromptSenderContext)
  const outlineSource = useMemo<ChatMarkdownOutlineSource | undefined>(() => (
    outlineOwnerMessageId && outlineSourceId
      ? {
        ownerMessageId: outlineOwnerMessageId,
        sourceId: outlineSourceId,
        onChange: onOutlineSourceChange,
      }
      : undefined
  ), [onOutlineSourceChange, outlineOwnerMessageId, outlineSourceId])
  const text = segmentText(segment).trim()
  if (!text) return null
  const markdown = (
    <div data-chat-reading-segment={segment.id}>
      <ChatMarkdown
        content={text}
        artifacts={artifacts}
        conversationId={conversationId}
        citations={citations}
        onImageClick={handleChatImageClick}
        outlineSource={outlineSource}
        onSendPrompt={onSendPrompt}
      />
    </div>
  )
  return settled
    ? <MarkdownStreamingContext.Provider value={false}>{markdown}</MarkdownStreamingContext.Provider>
    : markdown
})

const TimelineSegmentNode = memo(function TimelineSegmentNode({
  segment,
  toolCall,
  actionReceipt,
  artifacts,
  citations,
  conversationId,
  reasoningStreaming,
  reasoningDurationMs,
  reasoningPreviewActive,
  onReasoningExpand,
  defaultReasoningOpen = false,
  revealReasoning,
}: {
  segment: ChatMessageSegment
  toolCall?: ToolCallRecord
  actionReceipt?: McpActionReceiptData | null
  artifacts: ChatToolArtifact[]
  citations?: Map<CitationKey, CitationView>
  conversationId?: string | null
  reasoningStreaming: boolean
  reasoningDurationMs?: number | null
  reasoningPreviewActive: boolean
  onReasoningExpand: () => void
  defaultReasoningOpen?: boolean
  revealReasoning?: number
}) {
  if (segment.kind === 'tool') {
    return (
      <TimelineToolSegment
        segment={segment}
        toolCall={toolCall}
        actionReceipt={actionReceipt}
        artifacts={artifacts}
        conversationId={conversationId}
      />
    )
  }
  if (segment.kind === 'reasoning') {
    const reasoning = segmentText(segment)
    if (!reasoning.trim()) return null
    return (
      <ReasoningBlock
        defaultOpen={defaultReasoningOpen}
        revealRequest={revealReasoning}
        reasoning={reasoning}
        streaming={reasoningStreaming}
        previewActive={reasoningPreviewActive}
        onExpand={onReasoningExpand}
        durationMs={reasoningDurationMs}
      />
    )
  }
  if (!segmentText(segment).trim()) return null
  return (
    <TimelineTextSegment
      segment={segment}
      artifacts={artifacts}
      citations={citations}
      conversationId={conversationId}
    />
  )
}, (previous, next) => {
  if (previous.segment !== next.segment || previous.conversationId !== next.conversationId) return false
  if (next.segment.kind === 'reasoning') {
    return previous.reasoningStreaming === next.reasoningStreaming
      && previous.reasoningDurationMs === next.reasoningDurationMs
      && previous.reasoningPreviewActive === next.reasoningPreviewActive
      && previous.onReasoningExpand === next.onReasoningExpand
      && previous.defaultReasoningOpen === next.defaultReasoningOpen
      && previous.revealReasoning === next.revealReasoning
  }
  if (next.segment.kind === 'tool') {
    const tool = next.toolCall
    if (previous.toolCall !== tool) return false
    if (!tool || !isPresentationToolCall(tool)) return true
  } else if (!citationMapsEqual(previous.citations, next.citations)) return false
  // Derived arrays can change on every delta. Records are immutable; a replaced
  // image or late citation must still invalidate only the leaves that use it.
  return previous.artifacts === next.artifacts || (previous.artifacts.length === next.artifacts.length
    && previous.artifacts.every((artifact, index) => artifact === next.artifacts[index]))
})

/** macOS 经典放射状短线 spinner：8 根短线绕中心放射、透明度阶梯递增，整体步进旋转。 */
function TimelineSpinner({ size = 16, className }: { size?: number; className?: string }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <g className="kv-tick-spinner" stroke="currentColor" strokeWidth={1.8} strokeLinecap="round">
        {Array.from({ length: 8 }).map((_, i) => (
          <line
            key={i}
            x1="12"
            y1="3.5"
            x2="12"
            y2="7"
            transform={`rotate(${i * 45} 12 12)`}
            opacity={(i + 1) / 8}
          />
        ))}
      </g>
    </svg>
  )
}

function workingGroupTitle(t: I18n, generating: boolean, durationMs?: number | null, estimateMs?: number): string {
  if (generating) return t.chatMsgWorking
  if (durationMs != null && Number.isFinite(durationMs) && durationMs >= 0) {
    return t.chatMsgWorkedDuration.replace('{duration}', formatWorkDuration(durationMs))
  }
  if (estimateMs != null) return t.chatMsgWorkedEstimate.replace('{duration}', formatWorkDuration(estimateMs))
  return t.chatMsgWorked
}

function effectiveActionReceipt(
  tool: ToolCallRecord,
  overrides?: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null>,
): McpActionReceiptData | null {
  return overrides?.has(tool) ? (overrides.get(tool) ?? null) : mcpActionReceipt(tool)
}

function renderProcessSegments({
  segments,
  externalAgentId,
  toolCallById,
  actionReceipts,
  artifacts,
  citations,
  conversationId,
  messageStreaming,
  reasoningStreaming,
  reasoningDurationMs,
  reasoningDurationMsBySegmentId,
  reasoningSegmentCount,
  activeReasoningId,
  onReasoningExpand,
  revealReasoning,
}: {
  segments: ChatMessageSegment[]
  externalAgentId?: string
  toolCallById: ReadonlyMap<string, ToolCallRecord>
  actionReceipts?: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null>
  artifacts: ChatToolArtifact[]
  citations?: Map<CitationKey, CitationView>
  conversationId?: string | null
  messageStreaming: boolean
  reasoningStreaming: boolean
  reasoningDurationMs?: number | null
  reasoningDurationMsBySegmentId?: Record<string, number>
  reasoningSegmentCount: number
  activeReasoningId?: string
  onReasoningExpand: () => void
  revealReasoning?: number
}) {
  const nodes: ReactElement[] = []
  const renderSegment = (segment: ChatMessageSegment, defaultReasoningOpen = false) => {
    const tool = segment.kind === 'tool' ? toolCallById.get(segmentToolCallId(segment)) : undefined
    return (
      <TimelineSegmentNode
        segment={segment}
        toolCall={tool}
        actionReceipt={tool && actionReceipts?.has(tool) ? actionReceipts.get(tool) : undefined}
        artifacts={artifacts}
        citations={citations}
        conversationId={conversationId}
        reasoningStreaming={reasoningStreaming && segment.id === activeReasoningId}
        reasoningDurationMs={reasoningDurationMsBySegmentId?.[segment.id]
          ?? (reasoningSegmentCount === 1 ? reasoningDurationMs : null)}
        reasoningPreviewActive={segment.id === activeReasoningId}
        onReasoningExpand={onReasoningExpand}
        defaultReasoningOpen={defaultReasoningOpen}
        revealReasoning={revealReasoning}
      />
    )
  }
  const canGroup = (segment: ChatMessageSegment) => {
    if (segment.kind === 'reasoning') return true
    if (segment.kind !== 'tool') return false
    const tool = toolCallById.get(segmentToolCallId(segment))
    if (!tool) return false
    return !isAskUserToolName(toolRecordRawName(tool))
      && !hasAskUserStructuredContent(tool.structured_content ?? tool.structuredContent)
      && !tool.requires_confirmation && !tool.requiresConfirmation
      && !isPresentationToolCall(tool) && !messageFromKivioTool(tool)
      && !lifecycleSubagentProvider(tool, externalAgentId)
      && !(tool.source === 'external_cli' && canonicalToolName(tool) === 'agent')
      && !isNativeTaskToolCall(tool)
      && !effectiveActionReceipt(tool, actionReceipts)
  }
  for (let index = 0; index < segments.length; ) {
    const segment = segments[index]
    if (isSubagentTimelineSegment(segment)) {
      const event = segment.kind.subagent
      const parallel: typeof event[] = []
      index += 1
      if (event.status === 'started' && event.parentToolCallId) {
        while (index < segments.length) {
          const next = segments[index]
          if (!isSubagentTimelineSegment(next)) break
          const start = next.kind.subagent
          if (start.status !== 'started' || start.parentToolCallId !== event.parentToolCallId) break
          parallel.push(start)
          index += 1
        }
      }
      nodes.push(<SubagentLifecycleEvent key={segment.id} event={event} parallel={parallel}
        conversationId={conversationId} live={messageStreaming} />)
      continue
    }
    const lifecycleSubagent = (item: ChatMessageSegment) => {
      if (item.kind !== 'tool') return null
      const tool = toolCallById.get(segmentToolCallId(item))
      return tool && lifecycleSubagentProvider(tool, externalAgentId) ? tool : null
    }
    const firstLifecycleSubagent = lifecycleSubagent(segment)
    if (firstLifecycleSubagent) {
      // 连续派出的外部 CLI 子代理合并成一行「A 和 B 开始工作」。
      const batch = [firstLifecycleSubagent]
      index += 1
      while (index < segments.length) {
        const next = lifecycleSubagent(segments[index])
        if (!next) break
        batch.push(next)
        index += 1
      }
      nodes.push(<ExternalSubagentEvents key={segment.id} toolCalls={batch} live={messageStreaming} />)
      continue
    }
    if (!canGroup(segment)) {
      nodes.push(<div key={segment.id}>{renderSegment(segment)}</div>)
      index += 1
      continue
    }
    let end = index + 1
    while (end < segments.length && canGroup(segments[end])) end += 1
    const activity = segments.slice(index, end)
    {
      const tools = activity.flatMap(item => item.kind === 'tool'
        ? [toolCallById.get(segmentToolCallId(item))!] : [])
      const latest = activity[activity.length - 1]
      nodes.push(
        <ToolCallCluster
          key={segment.id}
          segments={activity}
          toolCalls={tools}
          toolCallById={toolCallById}
          messageStreaming={messageStreaming}
          onExpand={onReasoningExpand}
          revealReasoning={revealReasoning && activity.some(item => item.kind === 'reasoning') ? revealReasoning : undefined}
          latestReasoning={latest.kind === 'reasoning' ? {
            text: segmentText(latest), streaming: reasoningStreaming && latest.id === activeReasoningId,
          } : undefined}
        >
          {() => <WorkTimelineWindow rowHeight={36} rows={activity.map(item => <div key={item.id}>
            {item.kind === 'tool' ? <ToolCallErrorBoundary>
              <ToolCallBlock toolCall={toolCallById.get(segmentToolCallId(item))!}
                defaultOpen={activity.length === 1} conversationId={conversationId} />
            </ToolCallErrorBoundary> : renderSegment(item, activity.length === 1)}
          </div>)} />}
        </ToolCallCluster>,
      )
    }
    index = end
  }
  return <WorkTimelineWindow rows={nodes} rowHeight={48} />
}

/**
 * 一轮过程共用一个 Working 开关；产物前后的过程按时间顺序分别展示。
 * - 整轮生成中默认展开，后续过程不再被搬到已交付产物上方。
 * - 整轮结束后统一收起过程，历史首挂也默认收起。
 * - 用户手动点过开关后以用户操作为准。
 * - 折叠态只留 header，不挂组内 ReasoningBlock / ToolCallBlock / 过程旁白。
 */
function TimelineWorkHeader({ generating, open, title, onToggle, children }: {
  generating: boolean
  open: boolean
  title: string
  onToggle?: () => void
  children?: ReactNode
}) {
  return (
    <button
      type="button"
      onClick={onToggle}
      disabled={!onToggle}
      aria-expanded={onToggle ? open : undefined}
      data-chat-disclosure={onToggle ? true : undefined}
      data-tauri-drag-region="false"
      className="mb-1 flex w-full items-center gap-1.5 text-left text-[15px] leading-6 font-medium text-neutral-400 transition-colors hover:text-neutral-600 dark:text-neutral-500"
    >
      {generating ? (
        <TimelineSpinner size={16} className="shrink-0 text-neutral-400 dark:text-neutral-500" />
      ) : (
        <ChevronRight
          size={14}
          strokeWidth={2}
          className={`shrink-0 transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] ${open ? 'rotate-90' : ''}`}
        />
      )}
      <div className="flex min-w-0 items-center gap-1.5">
        <span className={`min-w-0 truncate ${generating ? 'chat-motion-tool-shimmer' : ''}`}>{title}</span>
        {children}
      </div>
    </button>
  )
}

function TurnWorkHeader({ work, title }: { work: TurnWorkDisclosure | undefined; title?: string }) {
  const t = useT()
  if (!work?.showHeader) return null
  return <TimelineWorkHeader generating={work.active} open={work.open}
    title={title ?? workingGroupTitle(t, work.active)} onToggle={() => work.onOpenChange(!work.open)} />
}

const TimelineGroupBlock = memo(function TimelineGroupBlock({
  segments,
  allProcessSegments,
  showHeader,
  precomputedSummary,
  userOpen,
  defaultOpen,
  animateDisclosure,
  onToggle,
  onReasoningExpand,
  revealReasoning,
  toolCalls,
  toolCallById,
  actionReceipts,
  artifacts,
  citations,
  conversationId,
  messageStreaming,
  workTitle,
  reasoningStreaming,
  reasoningDurationMs,
  reasoningDurationMsBySegmentId,
  reasoningSegmentCount,
}: {
  segments: ChatMessageSegment[]
  allProcessSegments: ChatMessageSegment[]
  showHeader: boolean
  precomputedSummary?: ReturnType<typeof summarizeToolGroup> | null
  userOpen: boolean | null
  defaultOpen: boolean
  animateDisclosure: boolean
  onToggle: () => void
  onReasoningExpand: () => void
  revealReasoning?: number
  toolCalls: ToolCallRecord[]
  toolCallById: ReadonlyMap<string, ToolCallRecord>
  actionReceipts?: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null>
  artifacts: ChatToolArtifact[]
  citations?: Map<CitationKey, CitationView>
  conversationId?: string | null
  messageStreaming: boolean
  workTitle: string
  reasoningStreaming: boolean
  reasoningDurationMs?: number | null
  reasoningDurationMsBySegmentId?: Record<string, number>
  reasoningSegmentCount: number
}) {
  const t = useT()
  const externalAgentId = useContext(ExternalSubagentRuntimeContext)
  const generating = messageStreaming
  const summary = useMemo(
    () => showHeader
      ? (precomputedSummary ?? summarizeToolGroup(allProcessSegments, toolCalls, toolCallById, messageStreaming))
      : null,
    [showHeader, precomputedSummary, allProcessSegments, toolCalls, toolCallById, messageStreaming],
  )
  const renderDetails = userOpen ?? defaultOpen

  if (!showHeader && (!renderDetails || segments.length === 0)) return null

  return (
    <section aria-label={segments.length ? t.chatMsgWorkGroups : undefined} className="not-prose"
      data-chat-process-group={segments.length > 0 || undefined}>
      {summary && <TimelineWorkHeader generating={generating} open={renderDetails} title={workTitle} onToggle={allProcessSegments.length ? onToggle : undefined}>
          {summary.diffStats && (
            <span className="shrink-0 font-mono text-[13px] tabular-nums">
              <span className="text-success">+{summary.diffStats.additions}</span>
              <span className="ml-1 text-red-500/80 dark:text-red-400/80">-{summary.diffStats.removals}</span>
            </span>
          )}
          {!renderDetails && summary.stoppedCount > 0 && (
            <span className="shrink-0 text-[var(--text-muted)]">{t.chatMsgStoppedOrSkipped.replace('{n}', String(summary.stoppedCount))}</span>
          )}
      </TimelineWorkHeader>}
      {segments.length > 0 && <ChatDisclosureBody open={renderDetails} animate={animateDisclosure}>
        {() => (
          <div className="space-y-1.5">
            {/* A new tool can move existing commentary into this group. Keep
                those segments visible instead of replaying opacity from zero. */}
            {renderProcessSegments({
              segments,
              externalAgentId,
              toolCallById,
              actionReceipts,
              artifacts,
              citations,
              conversationId,
              messageStreaming,
              reasoningStreaming: reasoningStreaming,
              reasoningDurationMs,
              reasoningDurationMsBySegmentId,
              reasoningSegmentCount,
              activeReasoningId: messageStreaming ? allProcessSegments.at(-1)?.id : undefined,
              onReasoningExpand,
              revealReasoning,
            })}
          </div>
        )}
      </ChatDisclosureBody>}
    </section>
  )
})

function awaitingAskUserPhase(value: unknown): boolean {
  if (!value || typeof value !== 'object' || !('askUser' in value)) return false
  const askUser = value.askUser
  if (!askUser || typeof askUser !== 'object') return false
  if (!('phase' in askUser) || typeof askUser.phase !== 'string') return true
  return askUser.phase === 'awaiting'
}

function isAwaitingAskUser(tool: ToolCallRecord): boolean {
  const structured = tool.structured_content ?? tool.structuredContent
  if (hasAskUserStructuredContent(structured)) return awaitingAskUserPhase(structured)
  if (!isAskUserToolName(toolRecordRawName(tool))) return false
  const status = normalizeToolCallStatus(tool.status)
  return status === 'pending' || status === 'running'
}

function isPendingPermissionTool(tool: ToolCallRecord): boolean {
  if (tool.requires_confirmation !== true && tool.requiresConfirmation !== true) return false
  const status = normalizeToolCallStatus(tool.status)
  return status === 'pending' || status === 'running'
}

type CachedSettledTimelineSegments = {
  completed: boolean
  delegationAnchorId: string | undefined
  toolCalls: readonly ToolCallRecord[]
  actionReceipts: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null> | undefined
  toolCallById: Map<string, ToolCallRecord>
  citations: Map<CitationKey, CitationView>
  headerSummary?: ReturnType<typeof summarizeToolGroup>
  prepared: {
    reasoningSegmentCount: number
    groupItems: TimelineGroupItem[]
    processGroups: Extract<TimelineGroupItem, { type: 'group' }>[]
    allProcessSegments: ChatMessageSegment[]
    presentationExclusions: Map<string, ReadonlySet<string>>
    fallbackIds: string[]
  }
}
const settledTimelineSegmentsCache = new WeakMap<readonly ChatMessageSegment[], CachedSettledTimelineSegments>()

function TimelineSegments({
  segments,
  toolCalls,
  actionReceipts,
  delegationAnchorId,
  delegationHostAnchorId,
  delegationRow,
  artifacts,
  conversationId,
  messageStreaming,
  workTitle,
  hasActiveWorkTitle = false,
  completed,
  cancelled,
  reasoningStreaming,
  reasoningDurationMs,
  reasoningDurationMsBySegmentId,
  outlineEligible = false,
  ownerMessageId,
  onOutlineSourceChange,
  turnWork,
  readingAnchor,
  revealReasoning,
}: {
  segments: ChatMessageSegment[]
  toolCalls: ToolCallRecord[]
  actionReceipts?: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null>
  delegationAnchorId?: string
  delegationHostAnchorId?: string
  delegationRow?: ReactElement
  artifacts: ChatToolArtifact[]
  conversationId?: string | null
  messageStreaming: boolean
  workTitle?: string
  hasActiveWorkTitle?: boolean
  completed: boolean
  cancelled: boolean
  reasoningStreaming: boolean
  reasoningDurationMs?: number | null
  reasoningDurationMsBySegmentId?: Record<string, number>
  outlineEligible?: boolean
  ownerMessageId: string
  onOutlineSourceChange?: (update: MarkdownOutlineSourceUpdate) => void
  turnWork?: TurnWorkDisclosure
  readingAnchor?: ChatReadingBlock
  revealReasoning?: number
}) {
  const t = useT()
  const resolvedWorkTitle = workTitle ?? workingGroupTitle(t, messageStreaming)
  // Inspecting a running reply must not open its completed Work by default.
  const [manualOpen, setManualOpen] = useWorkDisclosureChoice(
    completed ? 'timeline-work' : 'live-timeline-work', ownerMessageId,
  )
  const [searchOpened, setSearchOpened] = useState(false)
  const [dismissedReadingAnchor, setDismissedReadingAnchor] = useState<ChatReadingBlock>()
  const handleReasoningExpand = useCallback(() => {
    if (turnWork) turnWork.onOpenChange(true)
    else setManualOpen(true)
  }, [turnWork, setManualOpen])

  const livePreparedRef = useRef<{
    segments: readonly ChatMessageSegment[]
    toolCalls: readonly ToolCallRecord[]
    actionReceipts: ReadonlyMap<ToolCallRecord, McpActionReceiptData | null> | undefined
    delegationAnchorId: string | undefined
    toolCallById: Map<string, ToolCallRecord>
    citations: Map<CitationKey, CitationView>
    headerSummary?: ReturnType<typeof summarizeToolGroup>
    prepared: CachedSettledTimelineSegments['prepared']
  } | null>(null)

  const toolLookup = useMemo(() => {
    const byId = new Map<string, ToolCallRecord>()
    for (const toolCall of toolCalls) {
      const id = toolRecordId(toolCall)
      if (id) byId.set(id, toolCall)
    }
    return {
      toolCallById: byId,
      citations: buildCitationMap(toolCalls),
      prepareCandidateIds: [...new Set(toolCalls.flatMap(tool => {
        const presentation = artifactPresentationFromToolCall(tool)
        return presentation?.mode === 'prepare' ? presentation.artifactIds : []
      }))],
    }
  }, [toolCalls])

  const timelineData = useMemo(() => {
    if (!messageStreaming) {
      const cached = settledTimelineSegmentsCache.get(segments)
      if (
        cached
        && cached.completed === completed
        && cached.delegationAnchorId === delegationAnchorId
        && cached.toolCalls === toolCalls
        && cached.actionReceipts === actionReceipts
      ) {
        return cached
      }
    } else {
      const prev = livePreparedRef.current
      // Fast path for live text_delta bursts: when only the trailing answer/tool_loop
      // text segment grew and toolCalls + all preceding segment references match,
      // update only the trailing text group item in O(n) pointer checks instead of
      // rebuilding the entire timeline grouping structure.
      let prefixMatches = Boolean(
        prev
        && prev.segments.length === segments.length
        && segments.length >= 2
        && prev.toolCalls === toolCalls
        && prev.actionReceipts === actionReceipts
        && prev.delegationAnchorId === delegationAnchorId,
      )
      if (prefixMatches && prev) {
        for (let i = 0; i < segments.length - 1; i++) {
          if (prev.segments[i] !== segments[i]) {
            prefixMatches = false
            break
          }
        }
      }
      if (prefixMatches && prev) {
        const lastSeg = segments[segments.length - 1]
        const prevLastSeg = prev.segments[prev.segments.length - 1]
        const prevLastGroup = prev.prepared.groupItems.at(-1)
        if (
          lastSeg.kind === 'text'
          && prevLastSeg.kind === 'text'
          && lastSeg.id === prevLastSeg.id
          && lastSeg.phase === prevLastSeg.phase
          && prevLastGroup?.type === 'text'
          && prevLastGroup.segment === prevLastSeg
          && prev.prepared.presentationExclusions.size === 0
          && toolLookup.prepareCandidateIds.length === 0
        ) {
          const nextGroupItems = prev.prepared.groupItems.slice()
          nextGroupItems[nextGroupItems.length - 1] = { ...prevLastGroup, segment: lastSeg }
          const fastResult = {
            completed,
            delegationAnchorId,
            toolCalls,
            actionReceipts,
            toolCallById: prev.toolCallById,
            citations: prev.citations,
            headerSummary: prev.headerSummary,
            prepared: {
              ...prev.prepared,
              groupItems: nextGroupItems,
            },
          }
          livePreparedRef.current = { ...fastResult, segments }
          return fastResult
        }
      }
    }
    const { toolCallById, citations, prepareCandidateIds } = toolLookup
    const ordered = segments
    let reasoningSegmentCount = 0
    const referencedToolIds = new Set<string>()
    for (const segment of ordered) {
      if (segment.kind === 'reasoning') reasoningSegmentCount++
      else if (segment.kind === 'tool') {
        const id = segmentToolCallId(segment)
        if (id) referencedToolIds.add(id)
      }
    }
    const orphanTools = referencedToolIds.size === toolCallById.size
      ? []
      : toolCalls
        .filter((toolCall) => {
          const id = toolRecordId(toolCall)
          return id && !referencedToolIds.has(id)
        })
        .sort((left, right) => {
          const leftStarted = left.startedAt ?? left.started_at ?? 0
          const rightStarted = right.startedAt ?? right.started_at ?? 0
          return leftStarted - rightStarted
        })

    // Older histories can contain tool records without timeline segments.
    // They still belong to this Work, never a second tool list after the answer.
    const orphanSegments: ChatMessageSegment[] = orphanTools.map((tool, index) => ({
      id: `orphan-tool-${toolRecordId(tool)}`, kind: 'tool', phase: 'tool_loop',
      order: index, tool_call_id: toolRecordId(tool),
    }))
    const groupItems = groupTimelineSegments(
      orphanSegments.length > 0 ? [...orphanSegments, ...ordered] : ordered,
      messageStreaming ? 'running' : completed ? 'completed' : 'stopped',
      (segment, afterReply) => {
        if (segment.id === delegationAnchorId) return 'presentation'
        const tool = toolCallById.get(segmentToolCallId(segment))
        if (!tool) return
        if (effectiveActionReceipt(tool, actionReceipts) || messageFromKivioTool(tool) || isVisiblePresentation(tool) || isUserInjectedToolCall(tool)
          || isAwaitingAskUser(tool) || isPendingPermissionTool(tool)) return 'presentation'
        if (afterReply && tool.status) {
          const status = normalizeToolCallStatus(tool.status)
          if (status === 'running' || status === 'pending' || status === 'error') return 'presentation'
        }
        if (tool.source === 'external_cli') return 'external_cli'
      },
    )
    const processGroups = groupItems.filter((item): item is Extract<TimelineGroupItem, { type: 'group' }> => item.type === 'group')
    const allProcessSegments = processGroups.flatMap(item => item.segments)
    const hasPresentationItems = groupItems.some(item => item.type === 'presentation')
    const presentationExclusions = new Map<string, ReadonlySet<string>>()
    let fallbackIds: string[] = []
    if (hasPresentationItems || prepareCandidateIds.length > 0) {
      const answerTexts = groupItems.filter(item => item.type === 'text').map(item => segmentText(item.segment))
      const referencedIds = referencedArtifactIds(answerTexts)
      let inlineImageIds: Set<string> | undefined
      const presentedIds = new Set<string>()
      for (const item of groupItems) {
        if (item.type !== 'presentation') continue
        const tool = toolCallById.get(segmentToolCallId(item.segment))
        const presentation = tool ? artifactPresentationFromToolCall(tool) : null
        const inAnswer = presentation?.mode === 'generated_image'
          ? (inlineImageIds ??= referencedArtifactIds(answerTexts, 'image')) : referencedIds
        presentationExclusions.set(item.segment.id, new Set([...inAnswer, ...presentedIds]))
        presentation?.artifactIds.forEach(id => presentedIds.add(id))
      }
      fallbackIds = prepareCandidateIds.filter(id => !referencedIds.has(id) && !presentedIds.has(id))
    }
    const headerSummary = allProcessSegments.length > 0
      ? summarizeToolGroup(allProcessSegments, toolCalls, toolCallById, messageStreaming)
      : undefined
    const computed: CachedSettledTimelineSegments = {
      completed,
      delegationAnchorId,
      toolCalls,
      actionReceipts,
      toolCallById,
      citations,
      headerSummary,
      prepared: { reasoningSegmentCount, groupItems, processGroups, allProcessSegments, presentationExclusions, fallbackIds },
    }
    if (!messageStreaming) {
      settledTimelineSegmentsCache.set(segments, computed)
    } else {
      livePreparedRef.current = { ...computed, segments }
    }
    return computed
  }, [segments, toolCalls, toolLookup, actionReceipts, completed, messageStreaming, delegationAnchorId])
  const { toolCallById, citations, headerSummary, prepared } = timelineData

  const { reasoningSegmentCount, groupItems, processGroups, allProcessSegments, presentationExclusions, fallbackIds } = prepared
  const readingWork = !messageStreaming && Boolean(readingAnchor && (readingAnchor.inWork
    || allProcessSegments.some(segment => segment.id === readingAnchor.segmentId)))
  const readingOpened = readingWork && readingAnchor !== dismissedReadingAnchor
  const userOpen = searchOpened || readingOpened ? true : manualOpen
  const defaultOpen = messageStreaming || cancelled
  const lastReadingAnchor = useRef<ChatReadingBlock>()
  const lastReasoningReveal = useRef<number>()
  useLayoutEffect(() => {
    const reopenReading = Boolean(turnWork && readingOpened) && lastReadingAnchor.current !== readingAnchor
    const reopenReasoning = revealReasoning !== undefined && lastReasoningReveal.current !== revealReasoning
    if (reopenReading) lastReadingAnchor.current = readingAnchor
    if (reopenReasoning) lastReasoningReveal.current = revealReasoning
    if (turnWork) {
      if ((reopenReading || reopenReasoning) && !turnWork.open) turnWork.reveal()
    } else if (reopenReasoning) {
      setSearchOpened(true)
    }
  }, [readingAnchor, readingOpened, revealReasoning, turnWork])
  const showAnswer = !turnWork?.foldAnswer || turnWork.open
  // Offscreen Markdown unmounts as the reader scrolls. Register a long
  // timeline's headings once in document order, independently of those rows.
  const indexHeadings = groupItems.length > 16 && outlineEligible && !messageStreaming && showAnswer
  const timelineOutline = useMemo(() => {
    if (!indexHeadings || !onOutlineSourceChange) return null
    const items = groupItems.flatMap(item => item.type === 'text'
      ? outlineItemsForSource(JSON.stringify([ownerMessageId, item.segment.id]),
        getSettledMarkdownOutline(segmentText(item.segment).trim()).outline)
      : [])
    return { items, sources: new Set(items.map(item => item.sourceId)) }
  }, [groupItems, indexHeadings, onOutlineSourceChange, ownerMessageId])
  useLayoutEffect(() => {
    if (!onOutlineSourceChange || !timelineOutline?.items.length) return
    const sourceId = JSON.stringify([ownerMessageId])
    onOutlineSourceChange({ ownerMessageId, sourceId, items: timelineOutline.items })
    return () => onOutlineSourceChange({ ownerMessageId, sourceId, items: null })
  }, [timelineOutline, onOutlineSourceChange, ownerMessageId])
  const handleWorkToggle = useCallback(() => {
    setSearchOpened(false)
    setDismissedReadingAnchor(readingAnchor)
    setManualOpen(!(userOpen ?? defaultOpen))
  }, [defaultOpen, readingAnchor, setManualOpen, userOpen])
  const showFallbackFiles = !messageStreaming && completed && fallbackIds.length > 0
  if (turnWork && !turnWork.open && !showFallbackFiles && !delegationRow
    && groupItems.every(item => item.type === 'group' || (item.type === 'text' && !showAnswer))) return null
  const artifactById = new Map(artifacts.map(artifact => [artifactId(artifact), artifact]))
  const deferredKeys = new Set<string>()
  const lastWork = processGroups.at(-1)
  const lastWorkIndex = lastWork ? groupItems.lastIndexOf(lastWork) : -1
  // The turn owns the heading. Only adjacent leading work shares its row.
  // Direct replies with no process/tool_loop activity drop the pre-token Working
  // placeholder as soon as the first answer token arrives so completion never
  // unmounts a header above already-read paragraphs and jumps the answer up.
  const leadingGroup = groupItems[0]?.type === 'group' ? groupItems[0] : undefined
  const hasVisibleBodyItem = groupItems.some(item => item.type === 'presentation'
    || (item.type === 'text' && Boolean(segmentText(item.segment).trim())))
  const hasLiveWork = processGroups.length > 0
    || Boolean(delegationRow)
    || hasActiveWorkTitle
    || segments.some(segment => segment.kind !== 'text' || segment.phase === 'tool_loop' || segment.phase === 'auxiliary')
  const showWorkHeader = !turnWork && (processGroups.length > 0 || (messageStreaming && (!hasVisibleBodyItem || hasLiveWork)))
  function renderWorkGroup(segments: ChatMessageSegment[], key: string, showHeader: boolean) {
    return (
      <TimelineGroupBlock
        key={key}
        segments={segments}
        allProcessSegments={allProcessSegments}
        showHeader={showHeader}
        precomputedSummary={showHeader ? headerSummary : null}
        userOpen={turnWork?.open ?? userOpen}
        defaultOpen={defaultOpen}
        animateDisclosure={turnWork !== undefined || (!searchOpened && !readingOpened && manualOpen !== null)}
        onReasoningExpand={handleReasoningExpand}
        revealReasoning={revealReasoning}
        onToggle={handleWorkToggle}
        toolCalls={toolCalls}
        toolCallById={toolCallById}
        actionReceipts={actionReceipts}
        artifacts={artifacts}
        citations={citations}
        conversationId={conversationId}
        messageStreaming={messageStreaming}
        workTitle={resolvedWorkTitle}
        reasoningStreaming={reasoningStreaming && segments === lastWork?.segments}
        reasoningDurationMs={reasoningDurationMs}
        reasoningDurationMsBySegmentId={reasoningDurationMsBySegmentId}
        reasoningSegmentCount={reasoningSegmentCount}
      />
    )
  }
  const hasHostAnchor = (item: TimelineGroupItem) => Boolean(
    delegationHostAnchorId && (
      item.type === 'presentation'
        ? item.segment.id === delegationHostAnchorId
        : item.type === 'group'
          ? item.segments.some(segment => segment.id === delegationHostAnchorId)
          : false
    ),
  )
  let delegationPlaced = false
  let lastTextRowIndex = -1
  let lastTextGroupIndex = -1
  if (messageStreaming) {
    for (let i = groupItems.length - 1; i >= 0; i--) {
      const candidate = groupItems[i]
      if (candidate.type === 'text' && segmentText(candidate.segment).trim()) {
        lastTextGroupIndex = i
        break
      }
    }
  }
  const rows: ReactElement[] = []
  groupItems.forEach((item: TimelineGroupItem, index) => {
    if (item.type === 'presentation') {
      const tool = toolCallById.get(segmentToolCallId(item.segment))
      const receipt = tool ? <TimelineToolSegment
        key={item.segment.id}
        segment={item.segment}
        toolCall={tool}
        actionReceipt={actionReceipts?.get(tool)}
        artifacts={artifacts}
        conversationId={conversationId}
        excludedArtifactIds={presentationExclusions.get(item.segment.id)}
      /> : null
      if (item.segment.id === delegationAnchorId) {
        delegationPlaced = true
        const el = receipt ? <Fragment key={item.segment.id}>{delegationRow}{receipt}</Fragment> : delegationRow ?? null
        if (el) rows.push(el)
        return
      }
      if (receipt) rows.push(receipt)
      if (delegationRow && !delegationPlaced && hasHostAnchor(item)) {
        delegationPlaced = true
        rows.push(delegationRow)
      }
      return
    }
    if (item.type === 'text') {
      if (!showAnswer) return
      if (!segmentText(item.segment).trim()) return
      // Keep the trailing reply mounted. Earlier sections before the last work
      // group use the same offscreen blocks during long live runs and after completion.
      if (item.segment.phase === 'tool_loop' || item.segment.phase === 'auxiliary' || index < lastWorkIndex) {
        deferredKeys.add(item.segment.id)
      }
      const sourceId = JSON.stringify([ownerMessageId, item.segment.id])
      const workSource = timelineOutline?.sources.has(sourceId) ? sourceId : undefined
      const isSettledEarlierText = messageStreaming && (index < lastWorkIndex || index < lastTextGroupIndex)
      const hasOutlineTarget = Boolean(outlineEligible && onOutlineSourceChange)
      // Segments can be regrouped as tools arrive; entrance fades would
      // briefly hide text the user has already read.
      lastTextRowIndex = rows.length
      rows.push(
        <div key={item.segment.id} data-chat-work-source={workSource}>
          <TimelineTextSegment
            segment={item.segment}
            artifacts={artifacts}
            citations={citations}
            conversationId={conversationId}
            settled={isSettledEarlierText}
            outlineOwnerMessageId={hasOutlineTarget ? ownerMessageId : undefined}
            // Segment ids are only unique within their owning message.
            outlineSourceId={hasOutlineTarget ? sourceId : undefined}
            onOutlineSourceChange={hasOutlineTarget && !indexHeadings ? onOutlineSourceChange : undefined}
          />
        </div>,
      )
      return
    }
    const anchorHere = delegationRow && !delegationPlaced && hasHostAnchor(item)
    if (item === leadingGroup && showWorkHeader) {
      if (anchorHere) {
        delegationPlaced = true
        rows.push(delegationRow)
      }
      return
    }
    const firstGroup = item === processGroups[0]
    if (turnWork?.open ?? userOpen ?? defaultOpen) {
      const key = `work-after-${item.segments[0].id}`
      if (!firstGroup) deferredKeys.add(key)
      rows.push(renderWorkGroup(item.segments, key, false))
    }
    if (anchorHere) {
      delegationPlaced = true
      rows.push(delegationRow)
    }
  })
  if (delegationRow && !delegationPlaced) {
    if (messageStreaming && rows.length > 0) rows.push(delegationRow)
    else if (lastTextRowIndex >= 0) rows.splice(lastTextRowIndex, 0, delegationRow)
    else rows.push(delegationRow)
  }
  return (
    <section aria-label={t.chatMsgAnswerTimeline} className="space-y-1.5">
      {showWorkHeader && renderWorkGroup(leadingGroup?.segments ?? [], `work-${ownerMessageId}`, true)}
      <WorkTimelineWindow rows={rows} canDefer={row => deferredKeys.has(String(row.key))} rowHeight={96} />
      {showFallbackFiles && <section aria-label={t.chatMsgDeliveredFiles} className="not-prose text-xs text-neutral-500">
        <span>{t.chatMsgFiles}</span>
        <GeneratedFileArtifacts artifacts={fallbackIds.flatMap(id => {
          const artifact = artifactById.get(id)
          return artifact ? [artifact] : []
        })} includeImages conversationId={conversationId} />
        {fallbackIds.some(id => !artifactById.has(id)) && <span role="status">{t.chatMsgSomeFilesUnavailable}</span>}
      </section>}
    </section>
  )
}

function estimateSystemCardLines(text: string): number {
  let lines = 0
  for (const rawLine of text.split('\n')) {
    let units = 0
    for (let i = 0; i < rawLine.length; i++) {
      units += rawLine.charCodeAt(i) > 0x2e7f ? 2 : 1
    }
    lines += Math.max(1, Math.ceil(units / 90))
  }
  return lines
}

export function BotSystemTurnCard({
  turn,
  zh,
  onOpenSourceConversation,
}: {
  turn: Exclude<ParsedBotSystemTurn, { kind: 'kickoff' }>
  zh: boolean
  onOpenSourceConversation?: ((conversationId: string, focusMessageId?: string) => void) | null
}) {
  const t = useT()
  const { bots } = useBotsSnapshot()
  const [expanded, setExpanded] = useState(false)
  const bodyId = useId()

  if (turn.kind === 'item_wakeup') {
    const wakeupBody = turn.lines.join('\n')
    const collapsible = wakeupBody.length > 240 || estimateSystemCardLines(wakeupBody) > 5
    return (
      <div className="kv-bot-card-in my-1.5 rounded-xl border border-amber-200/75 bg-amber-50/55 px-3.5 py-2.5 text-[12px] dark:border-amber-800/50 dark:bg-amber-950/25">
        <div className="flex items-center gap-2 font-medium text-amber-900 dark:text-amber-200">
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-md bg-amber-500/15 text-amber-700 dark:text-amber-300" aria-hidden="true">
            <ListChecks size={11.5} />
          </span>
          <span>{turn.header}</span>
        </div>
        {wakeupBody.length > 0 && (
          <>
            <div
              id={bodyId}
              className={`chat-bot-system-body mt-1.5 select-text whitespace-pre-wrap [overflow-wrap:anywhere] pl-7 text-[11.5px] leading-relaxed text-[var(--text)]${collapsible && !expanded ? ' is-collapsed' : ''}`}
            >
              {wakeupBody}
            </div>
            {collapsible && (
              <div className="mt-1 flex justify-end">
                <Button
                  size="sm"
                  variant="ghost"
                  aria-expanded={expanded}
                  aria-controls={bodyId}
                  onClick={() => setExpanded((v) => !v)}
                >
                  {expanded ? t.chatShowLess : t.chatMessageExpand}
                </Button>
              </div>
            )}
          </>
        )}
      </div>
    )
  }

  const fromChat = turn.kind === 'work_request'
  const senderBot = turn.kind === 'work_reply'
    ? resolveBotByRef(bots, { id: turn.senderBotId, name: turn.senderName })
    : undefined
  const failed = turn.kind === 'work_reply' && turn.replyKind === 'failed'
  const status = turn.kind === 'work_request'
    ? turn.purpose === 'handoff' ? (zh ? '任务移交' : 'Handoff') : (zh ? '提问' : 'Question')
    : failed ? 'Failed'
      : turn.replyKind === 'needs_input' ? 'Needs input' : null
  const sourceId = turn.sourceConversationId
  const automation = sourceId?.startsWith('auto_')

  return (
    <div className="not-prose kv-timeline-notice" data-standalone="true">
      <div className="kv-timeline-notice-row">
        <button type="button" className="kv-timeline-notice-pill" aria-expanded={expanded}
          aria-controls={bodyId} onClick={() => setExpanded(value => !value)}>
          <span className="shrink-0">{fromChat && !automation ? (zh ? '消息来自对话' : 'Message from chat') : (zh ? '消息来自' : 'Message from')}</span>
          <span className="kv-timeline-notice-entity">
            {senderBot
              ? <BotAvatar avatar={senderBot.avatar} color={senderBot.color} size={16} roundedFull />
              : <GitBranch data-testid="bot-system-fallback-icon" size={14} aria-hidden="true" />}
            <span className="kv-timeline-notice-name">{turn.senderName}</span>
          </span>
          {status && <span className={failed ? 'text-[var(--danger)]' : undefined}>· {status}</span>}
          <ChevronRight size={12} aria-hidden="true" className={expanded ? 'rotate-90' : undefined} />
        </button>
      </div>
      <div id={bodyId} hidden={!expanded} className="my-1 max-w-full select-text text-start text-xs text-[var(--text)]">
        {turn.kind === 'work_request' && turn.subject && <p className="mb-1 font-medium">{turn.subject}</p>}
        <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{turn.body}</p>
        {!automation && sourceId && onOpenSourceConversation && (
          <Button size="sm" variant="ghost" onClick={() => onOpenSourceConversation(sourceId, turn.sourceMessageId)}>
            <ArrowUpRight size={13} aria-hidden="true" />
            {zh ? '查看来源对话' : 'Open source chat'}
          </Button>
        )}
      </div>
    </div>
  )
}

const USER_INLINE_BROWSER_SUFFIX = /\.(?:html?|xhtml)$/i
const USER_INLINE_TEXT_SUFFIX = /\.(?:md|markdown|mdx|rst|txt|log|tex|bib|jsonc?|jsonl|ya?ml|toml|ini|cfg|conf|env|properties|xml|csv|tsv|lock|diff|patch|gitignore|gitattributes|editorconfig|cs|fs|dart|lua|pl|r|scala|gradle|clj|exs?|erl|hs|ml|mm?|s|asm|zig|proto|graphql|sass|styl|sol|tf|cmake|ipynb|fish|psm1|cmd|astro)$/i
const USER_INLINE_EXTENSIONLESS = new Set(['makefile', 'dockerfile', 'license', 'readme', 'changelog', 'procfile', 'gemfile', 'rakefile', 'justfile'])

function openUserInlineFile(
  file: ParsedInlineFileRef,
  conversationId: string | null | undefined,
  openLinkFailedPrefix: string,
) {
  const lower = file.name.toLowerCase()
  const preview = !file.folder
    && (file.line !== undefined || !USER_INLINE_BROWSER_SUFFIX.test(file.name))
    && (USER_INLINE_EXTENSIONLESS.has(lower) || isSourceCodeFile(file.name) || USER_INLINE_TEXT_SUFFIX.test(file.name))
  if (preview && requestDockPreview(file.path, { line: file.line, conversationId })) return
  void api.openLocalFile(file.path, conversationId).catch((err) => notifyError(openLinkFailedPrefix + String(err)))
}

function renderUserTextEntities(
  part: string,
  bots: ReturnType<typeof useBotsSnapshot>['bots'],
  plugins: readonly ComposerPluginItem[],
  excludeBotId: string | null | undefined,
  openConversation: ((conversationId: string, messageId?: string) => void) | undefined,
  conversationId: string | null | undefined,
  openLinkFailedPrefix: string,
): ReactNode {
  type Span = { start: number; end: number; node: ReactNode }
  const spans: Span[] = []
  const overlaps = (start: number, end: number) => spans.some((s) => start < s.end && end > s.start)

  for (const [idx, match] of findBotMentions(part, bots, excludeBotId).entries()) {
    const ink = resolveBotInkColor(match.bot.color, match.bot.avatar.kind === 'mascot' ? match.bot.avatar.id : null)
    const style = { ['--bot-mention-color' as string]: isVeryLightHex(ink) ? 'var(--text)' : ink }
    const title = match.bot.soulSummary ? `${match.bot.name} — ${match.bot.soulSummary}` : match.bot.name
    const inner = (
      <>
        <BotAvatar avatar={match.bot.avatar} color={match.bot.color} paused={match.bot.paused} size={17} roundedFull />
        {'\u2060'}
        <span>{match.bot.name}</span>
      </>
    )
    const targetConvId = match.bot.homeConversationId
    spans.push({
      start: match.start,
      end: match.end,
      node: targetConvId && openConversation ? (
        <button
          key={`bot-${idx}-${match.start}`}
          type="button"
          className="chat-inline-entity"
          data-entity-kind="bot"
          data-bot-mention={match.bot.id}
          style={style}
          title={title}
          onClick={() => openConversation(targetConvId)}
        >
          {inner}
        </button>
      ) : (
        <span
          key={`bot-${idx}-${match.start}`}
          className="chat-inline-entity"
          data-entity-kind="bot"
          data-bot-mention={match.bot.id}
          style={style}
          title={title}
        >
          {inner}
        </span>
      ),
    })
  }

  for (const [idx, match] of findPluginMentions(part, plugins).entries()) {
    if (overlaps(match.start, match.end)) continue
    const title = match.plugin.description ? `${match.plugin.name} — ${match.plugin.description}` : match.plugin.name
    spans.push({
      start: match.start,
      end: match.end,
      node: (
        <span
          key={`plugin-${idx}-${match.start}`}
          className="chat-inline-entity"
          data-entity-kind="plugin"
          data-plugin-mention={match.plugin.id}
          title={title}
        >
          <PluginEntityIcon plugin={match.plugin} size={15} />
          {'\u2060'}
          <span>{match.plugin.name}</span>
        </span>
      ),
    })
  }

  for (const [idx, match] of findComposerFileMentions(part).entries()) {
    if (overlaps(match.start, match.end)) continue
    spans.push({
      start: match.start,
      end: match.end,
      node: (
        <button
          key={`file-${idx}-${match.start}`}
          type="button"
          className="chat-inline-entity"
          data-entity-kind="file"
          data-file-mention={match.file.path}
          title={match.file.path}
          onClick={() => openUserInlineFile(match.file, conversationId, openLinkFailedPrefix)}
        >
          <FileIcon name={match.file.name} folder={match.file.folder} size="1em" className="inline-block" />
          {'\u2060'}
          <span>{match.file.displayName}</span>
        </button>
      ),
    })
  }

  for (const [idx, match] of findInlineCommandOrSkillTokens(part).entries()) {
    if (overlaps(match.start, match.end)) continue
    spans.push({
      start: match.start,
      end: match.end,
      node: (
        <span
          key={`cmd-${idx}-${match.start}`}
          className="chat-inline-entity"
          data-entity-kind={match.kind}
          title={match.token}
        >
          {match.kind === 'skill'
            ? <SkillIcon size={14} strokeWidth={1.85} className="inline-block h-[0.95em] w-[0.95em]" />
            : <Terminal size="0.95em" strokeWidth={1.85} className="inline-block" aria-hidden="true" />}
          {'\u2060'}
          <span>{match.name}</span>
        </span>
      ),
    })
  }

  if (spans.length === 0) return part
  spans.sort((a, b) => a.start - b.start)
  const out: ReactNode[] = []
  let cursor = 0
  for (const span of spans) {
    if (span.start > cursor) out.push(part.slice(cursor, span.start))
    out.push(span.node)
    cursor = span.end
  }
  if (cursor < part.length) out.push(part.slice(cursor))
  return out
}

function UserMessageText({ text, conversationId }: { text: string; conversationId?: string | null }) {
  const t = useT()
  const { bots } = useBotsSnapshot()
  const plugins = useComposerPlugins()
  const currentBotId = useContext(BotDirectHistoryContext)?.botId
  const openDelegatedConversation = useContext(OpenDelegatedConversation)
  const [expanded, setExpanded] = useState(false)
  const bodyId = useId()
  const displayText = asyncReplyDisplayText(text) ?? text
  const visibleText = displayText.replace(/\[([^\]\n]+)\]\(#[^\s)]+\)/g, '$1')
  const collapsible = visibleText.length > 600 || visibleText.split('\n').length > 8
  return (
    <div className="chat-user-bubble min-w-0 max-w-full rounded-[20px] px-4 py-2.5 text-neutral-900">
      <div id={bodyId} className={`chat-user-message-text whitespace-pre-wrap [overflow-wrap:anywhere] text-[15px] leading-relaxed${collapsible && !expanded ? ' is-collapsed' : ''}`}>
        {displayText.split(/(\[[^\]\n]+\]\(#[^\s)]+\))/g).map((part, index) => {
          const link = /^\[([^\]]+)\]\((#[^\s)]+)\)$/.exec(part)
          return link
            ? <a key={index} href={link[2]} className="underline underline-offset-2" onFocus={() => setExpanded(true)}>{link[1]}</a>
            : <Fragment key={index}>{renderUserTextEntities(part, bots, plugins, currentBotId, openDelegatedConversation, conversationId, t.chatMsgOpenLinkFailed)}</Fragment>
        })}
      </div>
      {collapsible && (
        <div className="mt-1.5 flex justify-end">
          <Button size="sm" variant="ghost" aria-expanded={expanded} aria-controls={bodyId} onClick={() => setExpanded(value => !value)}>
            {expanded ? t.chatShowLess : t.chatMessageExpand}
          </Button>
        </div>
      )}
    </div>
  )
}

const settledTurnChangesCache = new WeakMap<ChatMessage, ReturnType<typeof resolveTurnChanges>>()
function getCachedTurnChanges(message: ChatMessage): ReturnType<typeof resolveTurnChanges> {
  if (settledTurnChangesCache.has(message)) {
    return settledTurnChangesCache.get(message) ?? null
  }
  const value = resolveTurnChanges(message)
  settledTurnChangesCache.set(message, value)
  return value
}

type PreparedMessageBubble = {
  bodyText: string
  delegationAnchorId: string | undefined
  delegationHostAnchorId: string | undefined
  attachments: NonNullable<ChatMessage['attachments']>
  toolCalls: ToolCallRecord[]
  actionReceipts: Map<ToolCallRecord, McpActionReceiptData | null>
  timelineSegments: ChatMessageSegment[]
  hasTimelineSegments: boolean
  renderArtifacts: ChatToolArtifact[]
  galleryImageArtifacts: ChatToolArtifact[]
  generatedFileArtifacts: ChatToolArtifact[]
  isDirectImageGenerationPending: boolean
  hasAnswerContent: boolean
  hasGeneratedImages: boolean
  hasGeneratedFiles: boolean
}

type CachedLiveMessagePrep = {
  recordedCalls: readonly ToolCallRecord[]
  delegated: ReturnType<typeof delegationForMessage>
  botDirectReceiptOwners: ReadonlyMap<string, { messageId: string; toolId: string }>
  conversationArtifactsById: ReadonlyMap<string, ChatToolArtifact> | undefined
  externalAgentId: string | null | undefined
  cancelled: boolean
  attachments: ChatMessage['attachments']
  messageArtifacts: ChatMessage['artifacts']
  segments: readonly ChatMessageSegment[]
  prefixBodyText: string
  rawPrefixJoined: string
  canFastPathTrailingText: boolean
  value: PreparedMessageBubble
}

type CachedSettledMessagePrep = {
  cancelled: boolean
  externalAgentId: string | null | undefined
  conversationArtifactsById: ReadonlyMap<string, ChatToolArtifact> | undefined
  delegations: readonly unknown[]
  botDirectReceiptOwners: ReadonlyMap<string, { messageId: string; toolId: string }>
  value: PreparedMessageBubble
}
const settledMessagePrepCache = new WeakMap<ChatMessage, CachedSettledMessagePrep>()

function MessageBubbleComponent({
  readOnly = false,
  message,
  conversationId,
  conversationArtifactsById,
  tokensPerSec,
  estimatedWorkDurationMs,
  reasoningDurationMs,
  reasoningDurationMsBySegmentId,
  reasoningStreaming = false,
  messageStreaming = false,
  cliConnectingAgent,
  animateEntrance = true,
  readingAnchor,
  revealReasoning,
  markdownStreaming = messageStreaming,
  turnWork,
  sentModels,
  onUpdateMessage,
  onRegenerateMessage,
  onReplyWithModel,
  replyOccupiedModels,
  onForkMessage,
  onRewindMessage,
  onDeleteMessage,
  onSaveMessageToNote,
  agentPlanOverride = null,
  onExecuteAgentPlan,
  isTrailingUserTurn = false,
  conversationStreaming = false,
  outlineEligible = false,
  onOutlineSourceChange,
  onSendPrompt,
  autoWorkReply,
}: MessageBubbleProps) {
  const t = useT()
  const connectingTitle = messageStreaming && cliConnectingAgent
    ? t.chatMsgConnecting.replace('{agent}', cliConnectingAgent.replace(/ CLI$/, ''))
    : undefined
  const isUser = message.role === 'user'
  const zh = useLang() === 'zh'
  const { children: delegations } = useContext(DelegationProjectionContext)
  const openDelegatedConversation = useContext(OpenDelegatedConversation)
  const botDirectReceiptOwners = useContext(BotDirectReceiptOwners)
  const externalAgentId = useContext(ExternalSubagentRuntimeContext)
  const inheritedSendPrompt = useContext(MessagePromptSenderContext)
  const effectiveSendPrompt = readOnly ? undefined : (onSendPrompt ?? inheritedSendPrompt)
  const showAnswer = !turnWork?.foldAnswer || turnWork.open
  const streamOutcome = message.stream_outcome ?? message.streamOutcome
  const cancelled = streamOutcome === 'cancelled'
    || Boolean(message.segments?.some(segment => segment.id.endsWith('_cancelled_synthesis')
      && /^seg_\d+_cancelled_synthesis$/.test(segment.id)))
  // 停止出字不一定是成功完成；取消、错误和中断后保留已有正文。
  const completed = !messageStreaming && !cancelled && (!streamOutcome || streamOutcome === 'completed')
  const prevRenderArtifactsRef = useRef<ChatToolArtifact[]>([])
  const livePrepRef = useRef<CachedLiveMessagePrep | null>(null)
  // 历史消息会被虚拟列表反复卸载/挂载；只让真正的流式预览播放进入动画，
  // 否则滚动时每个重新进入 DOM 的旧气泡都会淡入并上移，看起来像刷新且阻滞滚动。
  const playEntranceAnimation = messageStreaming && animateEntrance
  // 用户消息只有「刚发出」的那条播入场：在挂载这一刻判定一次（创建不到 3 秒）。
  // 打开会话载入的历史早已过时；虚拟列表日后重挂同一行也不会重播。
  const [playSentAnimation] = useState(() => isUser
    && Number.isFinite(message.timestamp)
    && Date.now() / 1000 - message.timestamp < SENT_ENTRANCE_WINDOW_S)
  // 「这条是否已落盘并允许历史操作」：门控重新生成。`onUpdateMessage` / `onDeleteMessage`
  // 在这里作为完整可变能力信号；MessageGroup 的在飞列不传它们，从而一次关掉这些入口。
  // 气泡上不再放编辑入口。多答组里每一条的删除在组页脚，不在这条操作行上。
  const canMutate = Boolean(onUpdateMessage && onDeleteMessage && onRegenerateMessage)
  const recordedCalls = message.tool_calls ?? message.toolCalls ?? EMPTY_TOOL_CALLS
  const delegated = useMemo(
    () => delegationForMessage(delegations, message.id, recordedCalls, messageStreaming),
    [delegations, message.id, messageStreaming, recordedCalls],
  )
  const prepared = useMemo<PreparedMessageBubble>(() => {
    if (!messageStreaming) {
      const cached = settledMessagePrepCache.get(message)
      if (
        cached
        && cached.cancelled === cancelled
        && cached.externalAgentId === externalAgentId
        && cached.conversationArtifactsById === conversationArtifactsById
        && cached.delegations === delegations
        && cached.botDirectReceiptOwners === botDirectReceiptOwners
      ) {
        return cached.value
      }
    } else if (!isUser && !message.degraded) {
      const prev = livePrepRef.current
      const rawSegments = message.segments
      if (
        prev
        && prev.canFastPathTrailingText
        && rawSegments
        && rawSegments.length >= 2
        && rawSegments.length === prev.segments.length
        && prev.recordedCalls === recordedCalls
        && prev.delegated === delegated
        && prev.botDirectReceiptOwners === botDirectReceiptOwners
        && prev.conversationArtifactsById === conversationArtifactsById
        && prev.externalAgentId === externalAgentId
        && prev.cancelled === cancelled
        && prev.attachments === message.attachments
        && prev.messageArtifacts === message.artifacts
      ) {
        const lastIndex = rawSegments.length - 1
        const lastSeg = rawSegments[lastIndex]
        const prevLastSeg = prev.segments[lastIndex]
        if (
          lastSeg.kind === 'text'
          && prevLastSeg.kind === 'text'
          && lastSeg.id === prevLastSeg.id
          && lastSeg.phase === prevLastSeg.phase
          && lastSeg.order === prevLastSeg.order
          && !lastSeg.id.endsWith('_synthesis_text')
          && !lastSeg.id.endsWith('_cancelled_synthesis')
        ) {
          let samePrefix = true
          for (let i = 0; i < lastIndex; i++) {
            if (rawSegments[i] !== prev.segments[i]) {
              samePrefix = false
              break
            }
          }
          if (samePrefix) {
            const lastRaw = lastSeg.text ?? ''
            const lastTrimmed = lastRaw.trim()
            const joinedBody = prev.prefixBodyText
              ? (lastTrimmed ? `${prev.prefixBodyText}\n\n${lastTrimmed}` : prev.prefixBodyText)
              : lastTrimmed
            const contentTrimmed = message.content.trim()
            const isMirror = !contentTrimmed
              || contentTrimmed === lastTrimmed
              || contentTrimmed === joinedBody
              || contentTrimmed === (prev.rawPrefixJoined + lastRaw).trim()
            if (isMirror) {
              const nextTimelineSegments = prev.value.timelineSegments.slice()
              nextTimelineSegments[nextTimelineSegments.length - 1] = lastSeg
              const nextBodyText = joinedBody || message.content
              const fastValue: PreparedMessageBubble = {
                ...prev.value,
                bodyText: nextBodyText,
                timelineSegments: nextTimelineSegments,
                hasAnswerContent: contentTrimmed !== DIRECT_IMAGE_GENERATION_PENDING && nextBodyText.trim().length > 0,
              }
              livePrepRef.current = {
                ...prev,
                segments: rawSegments,
                value: fastValue,
              }
              return fastValue
            }
          }
        }
      }
    }
    const attachments = message.attachments ?? []
    const deliveredMessageIds = new Set(recordedCalls.filter(messageFromKivioTool).map(toolRecordId))
    const directMessageIds = new Set<string>()
    const hiddenBotReceipt = (tool: ToolCallRecord) => {
      const receipt = directMessageReceipt(tool)
      if (receipt) {
        if (receipt.silent) return true
        const id = receipt.reference.messageId
        const owner = botDirectReceiptOwners.get(id)
        if ((owner && (owner.messageId !== message.id || owner.toolId !== toolRecordId(tool))) || directMessageIds.has(id)) return true
        directMessageIds.add(id)
        return false
      }
      const action = mcpActionReceipt(tool)
      return action?.resource === 'bot-call' && Boolean(action.silent)
    }
    const hiddenCalls = new Set(recordedCalls.filter(tool => delegated.represented.has(tool)
      || (deliveredMessageIds.size > 0 && deliveredMessageIds.has(kivioMessageReceiptId(tool) ?? ''))
      || isNativeWaitToolCall(tool) || isNativeIrcToolCall(tool) || isExternalChildToolCall(tool) || hiddenBotReceipt(tool)))
    const hiddenCallIds = new Set([...hiddenCalls].map(toolRecordId).filter(Boolean))
    const visibleCalls = hiddenCalls.size ? recordedCalls.filter(tool => !hiddenCalls.has(tool)) : recordedCalls
    const hasNativeTaskCall = visibleCalls.some(isNativeTaskToolCall)
    const lifecycleAgentsByCall = new Map<string, string[]>()
    if (hasNativeTaskCall) {
      for (const segment of message.segments ?? []) {
        if (!isSubagentTimelineSegment(segment)) continue
        const { parentToolCallId, agentId } = segment.kind.subagent
        const agentIds = lifecycleAgentsByCall.get(parentToolCallId)
        if (agentIds) agentIds.push(agentId)
        else lifecycleAgentsByCall.set(parentToolCallId, [agentId])
      }
    }
    const stopped = cancelled && !messageStreaming
    const toolCalls = lifecycleAgentsByCall.size || stopped ? visibleCalls.map((tool): ToolCallRecord => {
      // ACP / turn-scoped CLIs can end the prompt on Stop before native timers or subagents send a terminal update.
      if (stopped && (tool.status === 'running' || tool.status === 'pending')) {
        if (antigravitySchedule(tool)) return { ...tool, status: 'cancelled' }
        const normalized = normalizeStoppedExternalSubagent(tool, externalAgentId)
        if (normalized !== tool) return normalized
      }
      if (!isNativeTaskToolCall(tool)) return tool
      const agentIds = lifecycleAgentsByCall.get(toolRecordId(tool))
      if (!agentIds) return tool
      const structured = record(tool.structured_content ?? tool.structuredContent)
      const savedIds = Array.isArray(structured.timelineAgentIds) ? structured.timelineAgentIds : []
      return { ...tool, structured_content: { ...structured, timelineAgentIds: [...savedIds, ...agentIds] } }
    }) : visibleCalls
    // 错误卡片由消息列表统一展示，正文和分段都跳过旧消息里的同文副本。
    const degradedText = message.degraded?.text.trim() ?? ''
    const rawBodySegments = isUser ? [] : messageBodySegments(message)
    let bodyText: string
    if (message.role !== 'assistant') {
      bodyText = message.content
    } else {
      const joined = rawBodySegments
        .filter(segment => segment.kind === 'text')
        .map(segment => (segment.text ?? '').trim())
        .filter(Boolean)
        .join('\n\n')
      if (joined) {
        bodyText = joined
      } else if (message.segments?.some(segment => segment.kind === 'text'
        && segment.id.endsWith('_cancelled_synthesis')
        && /^seg_\d+_cancelled_synthesis$/.test(segment.id)
        && segment.text?.trim() === message.content.trim())) {
        bodyText = ''
      } else {
        bodyText = message.content
      }
    }
    const bodySegments = rawBodySegments.filter(
      segment => !degradedText || segment.kind !== 'text' || segmentText(segment).trim() !== degradedText,
    )
    const delegationCallIds = new Set([...delegated.represented, ...delegated.remainingReceipts.keys()].map(toolRecordId).filter(Boolean))
    const delegationAnchorId = bodySegments.find(segment => segment.kind === 'tool'
      && delegationCallIds.has(segmentToolCallId(segment)))?.id
    const hostAnchorCallId = delegated.hostAnchorTool ? toolRecordId(delegated.hostAnchorTool) : ''
    const delegationHostAnchorId = !delegationAnchorId && hostAnchorCallId
      ? bodySegments.find(segment => segment.kind === 'tool'
        && segmentToolCallId(segment) === hostAnchorCallId)?.id
      : undefined
    // 旧消息只有 reasoning/tool_calls/content 时也投影为同一个 Work。
    const visibleBody = bodySegments.some(segment => !isSubagentTimelineSegment(segment)
      && (segment.kind !== 'tool' || segment.id === delegationAnchorId || !hiddenCallIds.has(segmentToolCallId(segment))))
    if (!isUser && (!visibleBody || message.segments?.every(isSubagentTimelineSegment))
      && (message.reasoning?.trim() || toolCalls.length)) {
      const lifecycleSegments = bodySegments.filter(isSubagentTimelineSegment)
      bodySegments.length = 0
      if (message.reasoning?.trim()) bodySegments.push({
        id: 'legacy-reasoning', kind: 'reasoning', phase: 'tool_loop', order: 0, text: message.reasoning,
      })
      toolCalls.forEach((tool, index) => bodySegments.push({
        id: `legacy-tool-${toolRecordId(tool) || index}`, kind: 'tool', phase: 'tool_loop',
        order: index + 1, tool_call_id: toolRecordId(tool),
      }))
      if (bodyText.trim() && bodyText.trim() !== degradedText) bodySegments.push({
        id: 'legacy-answer', kind: 'text', phase: 'plain', order: toolCalls.length + 1, text: bodyText,
      })
      bodySegments.push(...lifecycleSegments)
    }
    const timelineSegments = positionSubagentTimeline(bodySegments).filter(
      segment => segment.kind !== 'tool' || segment.id === delegationAnchorId || !hiddenCallIds.has(segmentToolCallId(segment)),
    )
    const hasTimelineSegments = timelineSegments.length > 0
    const messageArtifacts = message.artifacts ?? []
    const toolArtifacts = toolCalls.flatMap((toolCall) => toolCall.artifacts ?? [])
    let cachedReferenceTexts: string[] | null = null
    const getArtifactReferenceTexts = () => (
      cachedReferenceTexts ??= [
        message.content,
        ...timelineSegments.map((segment) => segmentText(segment)),
      ]
    )
    const storedArtifacts = [...messageArtifacts, ...toolArtifacts]
    const generatedImages = cliGeneratedImages(toolCalls, storedArtifacts)
    const localArtifacts = [...storedArtifacts, ...generatedImages]
    const earlierReferencedArtifacts = conversationArtifactsById && conversationArtifactsById.size > 0
      ? (() => {
          const localIds = new Set(localArtifacts.map(artifactId))
          const selectedIds = new Set([
            ...referencedArtifactIds(getArtifactReferenceTexts()),
            ...toolCalls.flatMap(tool => artifactPresentationFromToolCall(tool)?.artifactIds ?? []),
          ])
          return [...selectedIds]
            .filter(id => !localIds.has(id))
            .flatMap(id => {
              const artifact = conversationArtifactsById.get(id)
              return artifact ? [artifact] : []
            })
        })()
      : []
    // A later reply may cite an artifact produced by an earlier turn. Only add
    // the cited or explicitly presented IDs so unrelated files cannot affect relative image matching.
    const nextRenderArtifacts = [...earlierReferencedArtifacts, ...localArtifacts]
    const prevRenderArtifacts = prevRenderArtifactsRef.current
    const renderArtifacts =
      prevRenderArtifacts.length === nextRenderArtifacts.length
      && prevRenderArtifacts.every((item, index) => item === nextRenderArtifacts[index])
        ? prevRenderArtifacts
        : (prevRenderArtifactsRef.current = nextRenderArtifacts)
    const legacyMessageArtifacts = messageArtifacts.filter((artifact) => !artifactId(artifact))
    const legacyToolCalls = toolCalls.map((toolCall) => ({
      ...toolCall,
      artifacts: (toolCall.artifacts ?? []).filter((artifact) => !artifactId(artifact)),
    }))
    const isDirectImageGenerationPending =
      !isUser && message.content.trim() === DIRECT_IMAGE_GENERATION_PENDING
    // 答案下方画廊：只挂「未引用 + 最后一轮截图」，避免 3 轮验收堆 9 张同名图
    const galleryImageArtifacts = selectGalleryImageArtifacts(
      [...legacyMessageArtifacts, ...generatedImages],
      legacyToolCalls,
      () => getArtifactReferenceTexts().join('\n\n'),
    )
    const generatedFileArtifacts = [
      ...legacyMessageArtifacts,
      ...legacyToolCalls.flatMap((toolCall) => toolCall.artifacts ?? []),
    ].filter((artifact) => !isImageArtifact(artifact))
    const hasAnswerContent =
      !isDirectImageGenerationPending &&
      bodyText.trim().length > 0 &&
      bodyText.trim() !== degradedText
    const hasGeneratedImages = galleryImageArtifacts.length > 0
    const hasGeneratedFiles = generatedFileArtifacts.length > 0

    const actionReceipts = new Map<ToolCallRecord, McpActionReceiptData | null>(delegated.remainingReceipts)
    for (const superseded of supersededBotCallErrors(toolCalls)) {
      actionReceipts.set(superseded, null)
    }

    const computed: PreparedMessageBubble = {
      bodyText,
      delegationAnchorId,
      delegationHostAnchorId,
      attachments,
      toolCalls,
      actionReceipts,
      timelineSegments,
      hasTimelineSegments,
      renderArtifacts,
      galleryImageArtifacts,
      generatedFileArtifacts,
      isDirectImageGenerationPending,
      hasAnswerContent,
      hasGeneratedImages,
      hasGeneratedFiles,
    }
    if (!messageStreaming) {
      settledMessagePrepCache.set(message, {
        cancelled,
        externalAgentId,
        conversationArtifactsById,
        delegations,
        botDirectReceiptOwners,
        value: computed,
      })
    } else if (!isUser) {
      const rawSegments = message.segments
      const tailSeg = rawSegments && rawSegments.length >= 2 ? rawSegments[rawSegments.length - 1] : undefined
      let tailSortsLast = Boolean(
        tailSeg
        && tailSeg.kind === 'text'
        && !tailSeg.id.endsWith('_synthesis_text')
        && !tailSeg.id.endsWith('_cancelled_synthesis')
        && rawBodySegments.at(-1) === tailSeg
        && timelineSegments.at(-1) === tailSeg,
      )
      if (tailSortsLast && rawSegments && tailSeg) {
        for (let i = 0; i < rawSegments.length - 1; i++) {
          const item = rawSegments[i]
          if (item.order > tailSeg.order || (item.order === tailSeg.order && item.id.localeCompare(tailSeg.id) > 0)) {
            tailSortsLast = false
            break
          }
        }
      }
      const canFastPathArtifacts = !conversationArtifactsById?.size
        && legacyMessageArtifacts.length === 0
        && generatedImages.length === 0
        && legacyToolCalls.every(tool => tool.artifacts.length === 0)
      const canFastPathTrailingText = tailSortsLast && !degradedText && canFastPathArtifacts
      let prefixBodyText = ''
      let rawPrefixJoined = ''
      if (canFastPathTrailingText) {
        const trimmedParts: string[] = []
        const rawParts: string[] = []
        for (let i = 0; i < rawBodySegments.length - 1; i++) {
          const seg = rawBodySegments[i]
          if (seg.kind !== 'text') continue
          const raw = seg.text ?? ''
          rawParts.push(raw)
          const trimmed = raw.trim()
          if (trimmed) trimmedParts.push(trimmed)
        }
        prefixBodyText = trimmedParts.join('\n\n')
        rawPrefixJoined = rawParts.join('')
      }
      livePrepRef.current = rawSegments ? {
        recordedCalls,
        delegated,
        botDirectReceiptOwners,
        conversationArtifactsById,
        externalAgentId,
        cancelled,
        attachments: message.attachments,
        messageArtifacts: message.artifacts,
        segments: rawSegments,
        prefixBodyText,
        rawPrefixJoined,
        canFastPathTrailingText,
        value: computed,
      } : null
    }
    return computed
  }, [botDirectReceiptOwners, cancelled, conversationArtifactsById, delegated, delegations, externalAgentId, isUser, message, messageStreaming, recordedCalls])
  const {
    bodyText,
    delegationAnchorId,
    delegationHostAnchorId,
    attachments,
    toolCalls,
    actionReceipts,
    timelineSegments,
    hasTimelineSegments,
    renderArtifacts,
    galleryImageArtifacts,
    generatedFileArtifacts,
    isDirectImageGenerationPending,
    hasAnswerContent,
    hasGeneratedImages,
    hasGeneratedFiles,
  } = prepared
  const waitingForWake = useMemo(() => {
    if (!messageStreaming) return false
    let hasRunning = false
    for (const tool of toolCalls) {
      if (normalizeToolCallStatus(tool.status) !== 'running') continue
      hasRunning = true
      if (!antigravitySchedule(tool)) return false
    }
    return hasRunning
  }, [messageStreaming, toolCalls])
  const activeWorkTitle = connectingTitle ?? (waitingForWake ? t.chatWaitingForScheduledWake : undefined)
  const outlineSource = useMemo<ChatMarkdownOutlineSource | undefined>(() => {
    if (!outlineEligible || messageStreaming || !onOutlineSourceChange) return undefined
    return {
      ownerMessageId: message.id,
      sourceId: JSON.stringify([message.id]),
      onChange: onOutlineSourceChange,
    }
  }, [message.id, messageStreaming, onOutlineSourceChange, outlineEligible])
  const [copied, setCopied] = useState(false)
  const [toolsExpanded, setToolsExpanded] = useState(false)
  // 消息级悬停：鼠标在这条消息上 → 底部操作/元信息条显示，移走 → 隐藏。
  // 显示走 onPointerEnter（送达可靠）；**隐藏不依赖 pointerleave**——悬停期间挂一个
  // document 级 pointermove，指针落在消息外即收起。移动事件是持续流，漏一帧还有
  // 下一帧，不存在「边界事件漏发一次就永久卡住」。监听只在悬停的那一条上活跃
  // （全局同时至多一个），handler 是一次 contains 判断。
  //
  // **不走 React state，走 DOM 属性 + CSS**（`[data-msg-hovered] .msg-hover-reveal`）：
  // 滚动时内容从静止的光标下滑过，WebKit 会随滚动连环补发 enter/leave，每滑过一条
  // 消息就是两次 setState = 两次整棵 MessageBubble 重渲（体内的 map/filter 每次产新
  // 数组，memo 的 ToolCallBlock 等照样全部重渲）——这是滚动不顺滑的主因之一。
  // 属性切换不进 React，重渲为零；React 重渲也不会碰这个非受控属性。
  //
  // ⚠️ 显隐的最终修复不在这里而在渲染层：操作行必须带 `[will-change:opacity]`
  // （见 AssistantMessageMeta / 下方用户操作行）。WKWebView 对非合成层的 opacity
  // 变化存在重绘失效——探针实测状态/类名/computed opacity 全部正确置 0，屏幕上
  // 旧画面滞留不消；提升为合成层后 opacity 由合成器每帧应用，不走重绘路径。
  const hoverRootRef = useRef<HTMLDivElement>(null)
  const hoverMoveCleanupRef = useRef<(() => void) | null>(null)
  const setBubbleHovered = (on: boolean) => {
    // 先清后挂（幂等）：重复 enter、或悬停期间根元素被 React 重挂，都不会漏掉旧监听。
    hoverMoveCleanupRef.current?.()
    hoverMoveCleanupRef.current = null
    const root = hoverRootRef.current
    if (!root) return
    root.toggleAttribute('data-msg-hovered', on)
    if (!on) return
    const onMove = (event: PointerEvent) => {
      const current = hoverRootRef.current
      if (!current || !(event.target instanceof Node) || !current.contains(event.target)) {
        setBubbleHovered(false)
      }
    }
    document.addEventListener('pointermove', onMove, { passive: true })
    hoverMoveCleanupRef.current = () => document.removeEventListener('pointermove', onMove)
  }
  // 悬停中整行被 virtualizer 卸载时，document 监听不能漏。
  useEffect(() => () => {
    hoverMoveCleanupRef.current?.()
    hoverMoveCleanupRef.current = null
  }, [])
  const hoverProps = {
    ref: hoverRootRef,
    onPointerEnter: () => setBubbleHovered(true),
    // 快路径：leave 真来了立刻收；没来由上面的 pointermove 兜底。
    onPointerLeave: () => setBubbleHovered(false),
  }
  // 工具调用超过 4 个时默认折叠（与思考过程一致）
  const toolsCollapsible = toolCalls.length > 4
  const agentPlan = message.agent_plan ?? message.agentPlan ?? agentPlanOverride
  const isAgentPlanMessage = Boolean(agentPlan?.document) || hasAgentPlanText(agentPlan?.plan)
  const turnSettledForChanges = !isUser
    && !messageStreaming
    && !markdownStreaming
    && !turnWork?.active
    && !turnWork?.foldAnswer
    && !isDirectImageGenerationPending
  const turnChanges = useMemo(
    () => (turnSettledForChanges ? getCachedTurnChanges(message) : null),
    [message, turnSettledForChanges],
  )

  const handleCopy = async () => {
    const ok = await copyToClipboard(message.content)
    if (!ok) return
    setCopied(true)
    window.setTimeout(() => setCopied(false), 2000)
  }

  const [kickoffGraceExpired, setKickoffGraceExpired] = useState(false)
  const parsedBotSystemTurn = useMemo(
    () => (isUser ? parseBotSystemTurnMessage(message.content) : null),
    [isUser, message.content],
  )
  const isKickoff = isUser && isBotKickoffMessage(message.content)
  useEffect(() => {
    if (!isKickoff || !isTrailingUserTurn || conversationStreaming) {
      setKickoffGraceExpired(false)
      return
    }
    const ageMs = Math.max(0, Date.now() - (message.timestamp || 0) * 1000)
    if (ageMs >= 4000) {
      setKickoffGraceExpired(true)
      return
    }
    const timer = window.setTimeout(() => setKickoffGraceExpired(true), 4000 - ageMs)
    return () => window.clearTimeout(timer)
  }, [conversationStreaming, isKickoff, isTrailingUserTurn, message.timestamp])

  if (isUser) {
    if (isKickoff) {
      if (!isTrailingUserTurn) {
        return (
          <div
            className="flex items-center gap-2 py-1.5 text-[11.5px] text-[var(--text-muted)]"
            role="status"
          >
            <span className="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400" aria-hidden="true">
              <Check size={10} strokeWidth={2.5} />
            </span>
            <span>{zh ? '已完成初始建档引导' : 'Initial setup'}</span>
            <span className="h-px max-w-16 flex-1 bg-[var(--theme-surface-border)]" aria-hidden="true" />
          </div>
        )
      }
      if (!conversationStreaming && kickoffGraceExpired) {
        return (
          <div
            className="kv-bot-card-in my-1 flex flex-wrap items-center gap-2 rounded-xl border border-amber-200/80 bg-amber-50/60 px-3 py-2 text-[12px] text-amber-800 dark:border-amber-800/50 dark:bg-amber-950/25 dark:text-amber-200"
            role="status"
          >
            <AlertCircle size={13.5} className="shrink-0 text-amber-600 dark:text-amber-400" aria-hidden="true" />
            <span>{zh ? '首轮招呼未完成，请检查智能体或模型配置' : 'Initial setup greeting did not complete'}</span>
            {onRegenerateMessage && (
              <Button size="sm" variant="ghost" onClick={() => void onRegenerateMessage(message.id)}>
                {zh ? '重试' : 'Retry'}
              </Button>
            )}
          </div>
        )
      }
      return (
        <div
          className="flex items-center gap-2 py-2 text-[12px] text-[var(--text-muted)]"
          role="status"
        >
          <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-500/85 animate-pulse" aria-hidden="true" />
          <span>Getting set up…</span>
        </div>
      )
    }

    const rawDirect = message.botDirectMessage ?? message.bot_direct_message
    const directMessage = botDirectMessageRef(rawDirect)
    const directHeader = parseBotDirectPromptHeader(message.content)
    const legacyDirectId = !directMessage && directHeader ? parseBotDirectPromptMessageId(message.content) : undefined
    if (directMessage || legacyDirectId) {
      const rawObj = record(rawDirect)
      const msgRecord = message as unknown as Record<string, unknown>
      const embeddedAvatar = parseBotAvatarValue(
        rawObj.fromBotAvatar ?? rawObj.senderAvatar ?? rawObj.peerAvatar ?? rawObj.avatar
        ?? msgRecord.fromBotAvatar ?? msgRecord.senderAvatar ?? msgRecord.avatar,
      )
      const embeddedColor = typeof rawObj.fromBotColor === 'string' ? rawObj.fromBotColor
        : typeof rawObj.senderColor === 'string' ? rawObj.senderColor
          : typeof rawObj.color === 'string' ? rawObj.color : undefined
      return <BotDirectReceipt
        reference={directMessage}
        fallbackMessageId={legacyDirectId}
        incoming
        standalone
        peerName={directHeader?.senderName ?? (typeof rawObj.fromBotName === 'string' ? rawObj.fromBotName : undefined)}
        subject={directHeader?.subject || (typeof rawObj.subject === 'string' ? rawObj.subject : undefined)}
        embeddedAvatar={embeddedAvatar}
        embeddedColor={embeddedColor}
      />
    }
    if (parsedBotSystemTurn && parsedBotSystemTurn.kind !== 'kickoff') {
      return (
        <BotSystemTurnCard
          key={message.id}
          turn={parsedBotSystemTurn}
          zh={zh}
          onOpenSourceConversation={openDelegatedConversation}
        />
      )
    }
    const hasText = message.content.trim().length > 0
    // R8（多模型一问多答）：本问发给 ≥2 个模型时，在 user 气泡顶部渲染模型标签行（如 @deepseek @qwen）。
    // 单模型不显示这行（sentModels 缺省或 <2）。
    const replyModelTags = (sentModels ?? []).filter((m) => (m.model ?? '').trim().length > 0)
    const showModelTags = replyModelTags.length >= 2
    return (
      <div
        {...hoverProps}
        className={`flex justify-end py-2 ${playSentAnimation ? 'chat-motion-sent-in' : ''}`}
      >
        <div className="flex min-w-0 max-w-[85%] flex-col items-end gap-1">
          {showModelTags && (
            <div className="flex flex-wrap items-center justify-end gap-1.5 pr-0.5">
              {replyModelTags.map((tag, index) => (
                <span
                  key={`${tag.model}-${index}`}
                  className="chat-user-bubble inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-[11px] font-medium text-neutral-500"
                  title={tag.providerId ? `${tag.model} | ${tag.providerId}` : (tag.model ?? '')}
                >
                  {tag.model && <ModelIcon model={tag.model} size={12} />}
                  <span className="max-w-[140px] truncate">@{tag.model}</span>
                </span>
              ))}
            </div>
          )}
          {attachments.length > 0 && (
            <ChatAttachments
              attachments={attachments}
              conversationId={conversationId}
              variant="user"
            />
          )}
          {message.botDirectReplyTo && <span className="text-xs text-[var(--text-muted)]">
            {zh ? '引用了私聊消息' : 'Quoted a private message'}
          </span>}
          {hasText && (
            <UserMessageText key={message.id} text={message.content} conversationId={conversationId} />
          )}
          {hasText && (
            <div
              className="msg-hover-reveal flex items-center gap-0.5 pr-0.5 opacity-0 transition-opacity duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] [will-change:opacity] focus-within:opacity-100"
            >
              <IconButton
                size="xs"
                onClick={() => void handleCopy()}
                label={copied ? t.chatMessageCopied : t.chatMessageCopy}
              >
                {copied ? <Check size={13} strokeWidth={2} className="chat-motion-pop" /> : <Copy size={13} strokeWidth={2} />}
              </IconButton>
              {onRewindMessage && (
                <IconButton
                  size="xs"
                  onClick={() => void onRewindMessage(message.id)}
                  label={t.chatMessageRewind}
                  title={t.chatMessageRewindHint}
                >
                  <RotateCcw size={13} strokeWidth={2} />
                </IconButton>
              )}
              {onForkMessage && (
                <IconButton
                  size="xs"
                  onClick={() => void onForkMessage(message.id)}
                  label={t.chatMessageFork}
                  title={t.chatMessageForkHint}
                >
                  <GitBranch size={13} strokeWidth={2} />
                </IconButton>
              )}
            </div>
          )}
        </div>
      </div>
    )
  }

  const hasDelegations = delegated.owned.length + delegated.remote.length > 0
  const delegationRow = hasDelegations ? <SharedSubagentGroup key="delegations" live={messageStreaming}
    disclosureId="delegations" members={[
      ...delegated.owned.map(child => asSubagentMember(child, openDelegatedConversation)),
      ...delegated.remote.map(receipt => asRemoteSubagentMember(receipt, zh)),
    ]} /> : undefined
  if (message.degraded && !hasAnswerContent && !hasTimelineSegments && !toolCalls.length && !hasDelegations
    && !message.reasoning && !hasGeneratedImages && !hasGeneratedFiles && !isAgentPlanMessage && !turnChanges) return null

  return (
    <MessagePromptSenderContext.Provider value={effectiveSendPrompt}>
    <MarkdownStreamingContext.Provider value={markdownStreaming}>
    <LiveRevealContext.Provider value={messageStreaming}>
    <WorkDisclosureScope.Provider value={conversationId ? JSON.stringify([conversationId, message.id]) : null}>
    <div
      {...hoverProps}
      className={`flex justify-start py-3 ${turnWork && !turnWork.open ? 'has-[>div:empty]:py-0' : ''} ${playEntranceAnimation ? 'chat-motion-bubble-in' : ''}`}
      data-chat-outline-owner={outlineEligible ? message.id : undefined}
    >
      <div className="w-full min-w-0">
        <TurnWorkHeader work={turnWork} title={activeWorkTitle} />
        {!turnWork && messageStreaming && !hasTimelineSegments
          && (!hasAnswerContent || Boolean(activeWorkTitle) || toolCalls.length > 0 || Boolean(message.reasoning?.trim()) || hasDelegations) && (
          <TimelineWorkHeader generating open title={activeWorkTitle ?? workingGroupTitle(t, true)} />
        )}
        {!hasTimelineSegments && delegationRow}
        {toolCalls.length > 0 && !hasTimelineSegments && (
          <section
            aria-label={t.chatMsgToolCalls}
            className={message.content.trim().length > 0 || message.reasoning ? 'mb-3' : ''}
          >
            {toolsCollapsible ? (
              <button
                type="button"
                onClick={() => setToolsExpanded((value) => !value)}
                className="mb-1 flex w-full items-center gap-1 text-left text-[11px] font-medium text-neutral-400 transition-colors hover:text-neutral-600 dark:text-neutral-500"
                aria-expanded={toolsExpanded}
                data-chat-disclosure
                data-tauri-drag-region="false"
              >
                <span>
                  {t.chatMsgToolCallsCount.replace('{n}', String(toolCalls.length))}
                </span>
              </button>
            ) : (
              <div className="mb-1 text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                {t.chatMsgToolCalls}
              </div>
            )}
            {toolsCollapsible && (
              <ChatDisclosureBody open={toolsExpanded}>
                <ClusteredToolCalls
                  toolCalls={toolCalls}
                  actionReceipts={actionReceipts}
                  artifacts={renderArtifacts}
                  conversationId={conversationId}
                />
              </ChatDisclosureBody>
            )}
            {!toolsCollapsible && (
              <ClusteredToolCalls
                toolCalls={toolCalls}
                actionReceipts={actionReceipts}
                artifacts={renderArtifacts}
                conversationId={conversationId}
              />
            )}
          </section>
        )}

        {Boolean((message.reasoning ?? '').trim()) && !hasTimelineSegments && (
          <ReasoningBlock
            reasoning={message.reasoning ?? ''}
            streaming={reasoningStreaming}
            previewActive={messageStreaming}
            durationMs={reasoningDurationMs}
          />
        )}

        {isDirectImageGenerationPending ? (
          <ImageGenerationPending />
        ) : hasTimelineSegments ? (
          <>
            <TimelineSegments
              segments={timelineSegments}
              toolCalls={toolCalls}
              actionReceipts={actionReceipts}
              delegationAnchorId={delegationAnchorId}
              delegationHostAnchorId={delegationHostAnchorId}
              delegationRow={delegationRow}
              artifacts={renderArtifacts}
              conversationId={conversationId}
              messageStreaming={messageStreaming}
              workTitle={activeWorkTitle ?? workingGroupTitle(t, messageStreaming, message.run_duration_ms, estimatedWorkDurationMs)}
              hasActiveWorkTitle={Boolean(activeWorkTitle)}
              completed={completed}
              cancelled={cancelled}
              reasoningStreaming={reasoningStreaming}
              reasoningDurationMs={reasoningDurationMs}
              reasoningDurationMsBySegmentId={reasoningDurationMsBySegmentId}
              outlineEligible={outlineEligible}
              ownerMessageId={message.id}
              onOutlineSourceChange={onOutlineSourceChange}
              turnWork={turnWork}
              readingAnchor={readingAnchor}
              revealReasoning={revealReasoning}
            />
            {hasGeneratedImages && (
              <GeneratedImageArtifacts
                artifacts={galleryImageArtifacts}
                conversationId={conversationId}
              />
            )}
            {hasGeneratedFiles && <GeneratedFileArtifacts artifacts={generatedFileArtifacts} conversationId={conversationId} />}
          </>
        ) : (
          ((showAnswer && hasAnswerContent) || hasGeneratedImages || hasGeneratedFiles) && (
            <section aria-label={t.chatMsgAnswer}>
              {(toolCalls.length > 0 || message.reasoning) && (
                <div className="mb-1 text-[11px] font-medium text-neutral-400 dark:text-neutral-500">
                  {t.chatMsgAnswer}
                </div>
              )}
              {showAnswer && hasAnswerContent && (
                <ChatMarkdown
                  content={bodyText}
                  artifacts={renderArtifacts}
                  conversationId={conversationId}
                  onImageClick={handleChatImageClick}
                  outlineSource={outlineSource}
                  onSendPrompt={effectiveSendPrompt}
                />
              )}
              {hasGeneratedImages && (
                <GeneratedImageArtifacts
                  artifacts={galleryImageArtifacts}
                  conversationId={conversationId}
                />
              )}
              {hasGeneratedFiles && <GeneratedFileArtifacts artifacts={generatedFileArtifacts} conversationId={conversationId} />}
            </section>
          )
        )}

        {isAgentPlanMessage && !isDirectImageGenerationPending && (
          <AgentPlanAction
            messageId={message.id}
            planState={agentPlan}
            disabled={messageStreaming}
            onExecute={onExecuteAgentPlan}
          />
        )}

        {turnChanges && (
          <TurnChangesCard
            messageId={message.id}
            conversationId={conversationId}
            changes={turnChanges}
          />
        )}

        {autoWorkReply && showAnswer && (
          <BotWorkReplyReceipt receipt={autoWorkReply} standalone />
        )}

        {showAnswer && hasAnswerContent && (
          <AssistantMessageMeta
            readOnly={readOnly}
            content={bodyText}
            reasoning={message.reasoning}
            timestamp={message.timestamp}
            tokensPerSec={tokensPerSec}
            runEntry={message.run_entry ?? message.runEntry}
            streamOutcome={message.stream_outcome ?? message.streamOutcome}
            usage={message.usage}
            onRegenerate={
              canMutate
                ? () => {
                    void onRegenerateMessage!(message.id)
                  }
                : undefined
            }
            onReplyWithModel={
              onReplyWithModel
                ? (providerId, model) => {
                    void onReplyWithModel(message.id, providerId, model)
                  }
                : undefined
            }
            replyOccupiedModels={replyOccupiedModels}
            onFork={
              onForkMessage
                ? () => {
                    void onForkMessage(message.id)
                  }
                : undefined
            }
            onSaveToNote={
              onSaveMessageToNote
                ? async () => onSaveMessageToNote(message.id)
                : undefined
            }
          />
        )}

        {attachments.length > 0 && (
          <ChatAttachments
            attachments={attachments}
            conversationId={conversationId}
            variant="assistant"
          />
        )}
      </div>
    </div>
    </WorkDisclosureScope.Provider>
    </LiveRevealContext.Provider>
    </MarkdownStreamingContext.Provider>
    </MessagePromptSenderContext.Provider>
  )
}

// memo：流式生成时历史消息 props 不变 → 跳过重渲染，避免每个 token 重新解析 Markdown
export const MessageBubble = memo(function MessageBubble(props: MessageBubbleProps) {
  const irc = props.message.irc_message ?? props.message.ircMessage
  const bubble = irc ? null : props.message.delegation_task_id
    ? <DelegationCompletion taskId={props.message.delegation_task_id} timestamp={props.message.timestamp} />
    : <MessageBubbleComponent {...props} />
  if (!irc && props.message.role !== 'user') return bubble
  const events = props.message.segments?.filter(isSubagentTimelineSegment)
  if (!events?.length) return bubble
  return <>
    {bubble}
    <TurnWorkHeader work={props.turnWork} />
    <TimelineSegments segments={positionSubagentTimeline(events)} toolCalls={EMPTY_TOOL_CALLS} artifacts={[]}
      ownerMessageId={props.message.id} conversationId={props.conversationId}
      completed cancelled={false} messageStreaming={false} reasoningStreaming={false} turnWork={props.turnWork} />
  </>
})
