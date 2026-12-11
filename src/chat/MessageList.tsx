import { ErrorNotice } from '../components/AppNotice'
import { Button } from '../components/Button'
import { chatApi } from './api'
import { notifyError } from '../components/appNoticeStore'
import {
  memo, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore,
  type ComponentProps, type RefObject,
} from 'react'
import { ChevronDown, CircleStop, GitFork, RotateCcw } from 'lucide-react'
import {
  observeElementOffset as observeVirtualOffset,
  observeElementRect as observeVirtualRect,
  useVirtualizer,
  type Range,
  type ReactVirtualizerOptions,
  type Virtualizer,
} from '@tanstack/react-virtual'
import type { AgentPlanState, ChatMessage, ChatToolArtifact, Conversation, ConversationContextState, DegradedAnswer } from './types'
import { ExternalSubagentRuntimeContext } from './externalSubagentMember'
import type { QueuedMessage } from './hooks/useMessageQueue'
import { QueuedMessages } from './QueuedMessages'
import { isNativeTaskToolCall, isSubagentTimelineSegment, toolRecordId, userSteerId, userFollowUpId } from './segments'
import { MessageBubble, type TurnWorkDisclosure } from './MessageBubble'
import { MessagePromptSenderContext } from './messagePromptSender'
import { DelegationProjectionContext, isDelegationPending, OpenDelegatedConversation, useDelegationProjection } from './delegation'
import {
  botDirectMessageRef,
  isRetiredBotRelay,
  isRetiredBotRelayTitle,
  parseBotDirectPromptHeader,
  parseBotSystemTurnMessage,
  parseBotWorkRequestId,
} from '../api/botContracts'
import { hasExplicitOrSubstantiveAnswer, messageBodyText } from './messageBody'
import { kivioMcpInvocation } from './kivioMcpTool'
import {
  BotDirectReceiptOwners,
  BotDirectReplyTargets,
  BotWorkRequestTargets,
  directMessageReceipt,
  type BotWorkReplyReceiptData,
} from './mcpActionReceipts'
import { DegradedAnswerCard } from './DegradedAnswerCard'
import { MessageGroup } from './MessageGroup'
import { useMultiAnswerViewMode } from './multiAnswerViewMode'
import { MessageNavigator } from './ChatMessageNavigator'
import { ChatHeadingOutline } from './ChatHeadingOutline'
import type { MarkdownOutlineSourceUpdate } from './ChatMarkdown'
import type { MarkdownHeadingOutlineItem } from './markdownHeadingOutline'
import { MessageContextMenu, type MessageMenuAnchor } from './MessageContextMenu'
import { AddSelectionToChat } from './AddSelectionToChat'
import { copyToClipboard } from '../utils/clipboard'
import { AgentHandoffDivider, TimelineDivider, TurnModelDivider } from './TimelineDivider'
import { CompactionDivider } from './CompactionDivider'
import { CompactionInProgress } from './CompactionInProgress'
import { CompactionSummaryPanel } from './CompactionSummaryPanel'
import { ContextClearDivider } from './ContextClearDivider'
import { resolveCompactionBoundaries, type CompactionBoundaryView } from './compactionBoundary'
import { resolveClearBoundaries, type ContextClearBoundaryView } from './contextClearBoundary'
import { hasAgentPlanText } from './agentPlan'
import { artifactId } from './artifactPresentation'
import { assistantTurnSpan, foldMessageGroups, isLastAssistantTurn, occupiedReplyModels } from './messageGroups'
import {
  activeMessageNavigatorNodeId,
  buildMessageNavigatorNodes,
  visibleMessageNavigatorNodeIds,
  type MessageNavigatorNode,
} from './messageNavigator'
import { getSnapshot, useLiveStreamSnapshot, useStreamCoarse, useStreamSelector } from './streamingStore'
import type { ConversationStreamSnapshot } from './conversationRuns'
import { StreamStatusLine } from './StreamStatusLine'
import { getActiveGroup, useLiveGroupStructureKey } from './groupStreamingStore'
import { isNestedColumnInput, ScrollFollowingContext, useScrollFollow } from './scroll/useScrollFollow'
import { usePresence } from './dock/workspacePanelMotion'
import {
  chatMessageLayoutRevision,
  chatMessageReadingRevision,
  correctCachedChatRow,
  estimateMessageRenderHeight,
  estimateMessageRenderCost,
  getCachedRowMeasurement,
  layoutScopedVirtualKey,
  measureChatVirtualRow,
  remeasureMountedChatRows,
  sendReserveHeight,
  restoreMeasurementSnapshot,
  saveMeasurementSnapshot,
  setCachedRowMeasurement,
  shouldAdjustChatItemSizeChange,
  unobservedChatRowSize,
} from './messageListVirtualization'
import { i18n, type I18n, type Lang } from '../components/i18n'
import { isChatPerfProbeEnabled, measureChatSurface, recordChatPerfSample, useChatPerfRenderProbe } from './chatPerformanceProbe'
import {
  beginMessageNavigationHydrate,
  beginStreamSettleEagerHydrate,
  endMessageNavigationHydrate,
  noteChatViewportScrollActivity,
  resetMessageNavigationStore,
} from './messageNavigationStore'
import { createLiveRowModel } from './liveRowModel'
import { useLiveRowMeasurement } from './hooks/useLiveRowMeasurement'
import { useChatWidthLayout } from './hooks/useChatWidthLayout'
import {
  captureLiveReadingPosition, readingGroupRowKey, resolveChatReadingBlock,
  recallChatReadingPosition, rememberChatReadingPosition, type ChatReadingBlock, type ChatReadingPosition,
} from './chatReadingPosition'
import { EMPTY_HISTORY_ARTIFACTS, EMPTY_HISTORY_DIRECTORY } from './conversationHistoryWindow'


export interface AssistantStreamStats {
  messageId: string
  tokensPerSec: number
  reasoningDurationMs?: number | null
  reasoningDurationMsBySegmentId?: Record<string, number>
}

type OutlineSourceRecord = {
  ownerMessageId: string
  sourceId: string
  items: MarkdownHeadingOutlineItem[]
}

function sameOutlineItems(a: readonly MarkdownHeadingOutlineItem[], b: readonly MarkdownHeadingOutlineItem[]): boolean {
  return a.length === b.length && a.every((item, index) => {
    const other = b[index]
    return item.anchorId === other.anchorId && item.title === other.title && item.depth === other.depth
  })
}

export interface MessageListProps {
  externalAgentId?: string
  waitingForBackgroundTasks?: boolean
  density?: 'default' | 'compact'
  conversationId?: string | null
  botId?: string | null
  messages: ChatMessage[]
  pendingInjections?: QueuedMessage[]
  canInsertQueuedMessage?: boolean
  onInsertQueuedMessage?: (id: string) => void
  onRemoveQueuedMessage?: (id: string) => void
  onRestoreQueuedMessage?: (id: string) => void
  agentHandoffs?: Conversation['agent_handoffs']
  externalHistory?: Conversation['external_history']
  forkOrigin?: Conversation['forked_from']
  onOpenConversation?: (id: string, focusMessageId?: string) => void
  historyGap?: Conversation['history_gap']
  historyStart?: number
  historyRevision?: number
  historyTurnCount?: number
  historyDirectory?: NonNullable<Conversation['history_directory']>
  historyArtifacts?: ChatToolArtifact[]
  onLoadHistory?: (edge: 'older' | 'gap-start' | 'gap-end') => void | Promise<void>
  historyLoadError?: string | null
  onFocusHistoryMessage?: (conversationId: string, messageId: string, signal: AbortSignal, anchorMessageId?: string) => void | Promise<void>
  renderRequestId?: number
  onInitialRender?: (conversationId: string, requestId: number) => void
  agentPlanState?: AgentPlanState | null
  assistantStreamStatsByMessageId?: Record<string, AssistantStreamStats>
  onUpdateMessage?: (messageId: string, content: string) => Promise<void>
  onRegenerateMessage?: (messageId: string, newContent?: string) => Promise<void>
  onReplyWithModel?: (messageId: string, providerId: string, model: string) => Promise<void>
  sessionProviderId?: string
  sessionModel?: string
  onForkMessage?: (messageId: string) => Promise<void>
  onRewindMessage?: (messageId: string) => Promise<void>
  onDeleteMessage?: (messageId: string) => Promise<void>
  messageDeleteLabel?: string
  onSaveMessageToNote?: (messageId: string) => Promise<boolean>
  onExecuteAgentPlan?: (messageId: string) => Promise<void> | void
  onSendPrompt?: (prompt: string) => void
  // 多模型一问多答（任务 06-30）：多答组「选中条」映射 + 点选回调。
  groupSelections?: Record<string, string>
  onSetGroupSelection?: (groupId: string, messageId: string) => void
  contextState?: ConversationContextState | null
  compactionInProgress?: boolean
  animateClearBoundaryId?: string | null
  lang?: Lang
  /** 全局搜索：打开会话后滚到该消息并短暂高亮。 */
  focusMessageId?: string | null
  focusReasoning?: boolean
  onFocusMessageHandled?: () => void
}

const LIST_EDGE_PADDING_PX = 16
// 只在状态行已有的上内边距（StreamStatusLine 的 py-2）内缓动，保留普通消息间距。
const STATUS_LINE_MAX_LAG_PX = 8
// 尾部容器的下内边距（tail 的 pb-0.5）；贴底固定时墨墨停在完全滚到底时的同一位置。
const TAIL_BOTTOM_PADDING_PX = 2
// Per-frame cap on pre-paint row corrections; React's own limit is 50 nested updates.
const MAX_COMMIT_ROW_CORRECTIONS = 4
const MESSAGE_NAVIGATOR_MIN_TURNS = 2

// 导航器高亮同步的最小间隔。这趟同步是 querySelectorAll + 逐行 getBoundingClientRect，
// 若 virtualizer 在同一帧里刚写过 DOM，第一下 gBCR 就是整文档强制 reflow——每帧跑一次
// 正是滚动不顺滑的主因之一。高亮不需要 120fps，8 次/秒足够。
const NAVIGATOR_SYNC_INTERVAL_MS = 120
// 导航跳转后等目标行挂载 + 重内容 hydrate + 高度稳定的上限。
// 估算 → 实测 的纠正通常 1~3 帧；代码块同步 hydrate 后偶发再撑一帧。
const NAVIGATOR_SETTLE_MAX_FRAMES = 48
// 准备阶段：目标行自身高度稳定帧数。
const NAVIGATOR_SETTLE_STABLE_FRAMES = 3
// 跳转后 paint 前钉住：邻居重测 + 图片/异步块还会改 translateY。
const NAVIGATOR_HOLD_MAX_FRAMES = 28
const NAVIGATOR_HOLD_STABLE_FRAMES = 4
// 与 virtualizer overscan 对齐，跳转后首屏邻居尽量已测过高。
const NAVIGATOR_FORCE_MOUNT_RADIUS = 6
// 收尾再锁几帧，挡住 force-mount 拆除后的迟到测高。
const NAVIGATOR_UNLOCK_FRAMES = 10
// 只认 heavy island；data-chat-markdown-pending 从未写入，留着只会制造「假覆盖」。
const NAVIGATOR_PENDING_SELECTOR = '[data-chat-heavy-hydrated="false"], [data-chat-async-pending="true"]'
const NAVIGATOR_ALIGN_EPSILON_PX = 1
const HEADING_NAVIGATOR_TOP_INSET_PX = 16
// 布局稳定后尽早揭开；慢媒体或持续重排最多挡住已挂载的正文 2 秒。
const OPEN_SETTLE_MAX_MS = 2_000
const OPEN_SETTLE_QUIET_MS = 80
const MAX_RETAINED_HTML_FRAMES = 2

type CachedMessageEstimate = { width: number; cost: number; height: number }
const estimatedMessageMetricsCache = new WeakMap<ChatMessage, CachedMessageEstimate>()

function estimateSingleMessageMetrics(message: ChatMessage, width: number): CachedMessageEstimate {
  const cached = estimatedMessageMetricsCache.get(message)
  if (cached && cached.width === width) return cached
  const textSegments = (message.segments ?? []).filter((segment) => segment.kind === 'text')
  const texts = textSegments.length > 0
    ? textSegments.map((segment) => segment.text ?? '')
    : [message.content ?? '']
  const toolCalls = message.tool_calls ?? message.toolCalls ?? []
  const artifactCount = (message.artifacts ?? []).length
    + toolCalls.reduce((sum, toolCall) => sum + (toolCall.artifacts ?? []).length, 0)
  const cost = estimateMessageRenderCost({
    texts,
    toolCallCount: toolCalls.length,
    timelineSegmentCount: (message.segments ?? []).length,
    attachmentCount: (message.attachments ?? []).length,
    artifactCount,
  })
  const height = estimateMessageRenderHeight({
    texts,
    width,
    toolCallCount: toolCalls.length,
    attachmentCount: (message.attachments ?? []).length,
    artifactCount,
  })
  const computed = { width, cost, height }
  estimatedMessageMetricsCache.set(message, computed)
  return computed
}

type CachedSettledTimelineProjection = {
  folded: ReturnType<typeof foldMessageGroups>
  historyItems: HistoryRenderItem[]
  hasGroupItems: boolean
  measurementKeys: string[]
  measurementRevision: string
  renderIndexByKey: Map<string, number>
  outlineRenderIndexByOwner: Map<string, number>
  loadedNavigatorNodes: MessageNavigatorNode[]
}

type CachedBaseMessageProjection = {
  botId: string | null
  historyArtifacts: readonly ChatToolArtifact[]
  messages: ChatMessage[]
  messageIndexById: Map<string, number>
  historyAssistantIds: string[]
  historyGroupIds: string[]
  hasSubagentWorkInHistory: boolean
  botDirectReceiptOwners: Map<string, { messageId: string; toolId: string }>
  botDirectReplyTargets: Map<string, { peerBotId?: string; peerName?: string }>
  botWorkRequestTargets: Map<string, { sourceConversationId?: string; senderName: string; subject?: string }>
  conversationArtifactsById: Map<string, ChatToolArtifact>
  settledAutoWorkReplies: Map<string, BotWorkReplyReceiptData>
  liveAutoWorkReplies: Map<string, BotWorkReplyReceiptData>
  settledTimeline?: CachedSettledTimelineProjection
}
type SingleMessageBaseFacts = {
  hasSubagentTimeline: boolean
  hasSubagentWork: boolean
  isSubagentResult: boolean
  isIrc: boolean
  retiredInBotChat: boolean
  retiredOutsideBotChat: boolean
  incomingDirect: { messageId: string; senderBotId?: string; senderName?: string } | null
  workRequest: {
    reqId: string
    alsoMessageId: boolean
    target: { sourceConversationId?: string; senderName: string; subject?: string }
    isQuestion: boolean
    sourceConversationId?: string
    senderName: string
  } | null
  hasExplicitBotReply: boolean
  hasCompletedNonEmptyAnswer: boolean
  directReceipts: Array<{ id: string; recipientBotId?: string; peerName?: string; silent: boolean; toolId: string }>
  artifacts: Array<[string, ChatToolArtifact]>
}
const singleMessageBaseFactsCache = new WeakMap<ChatMessage, SingleMessageBaseFacts>()

function getSingleMessageBaseFacts(message: ChatMessage): SingleMessageBaseFacts {
  const cached = singleMessageBaseFactsCache.get(message)
  if (cached) return cached
  const hasSubagentTimeline = Boolean(message.segments?.some(isSubagentTimelineSegment))
  const isSubagentResult = message.role === 'assistant' && message.id.startsWith('subagent-result-')
  const toolCalls = message.tool_calls ?? message.toolCalls ?? []
  const hasSubagentWork = hasSubagentTimeline
    || (message.role === 'assistant' && (isSubagentResult || toolCalls.some(isNativeTaskToolCall)))
  const isIrc = Boolean(message.irc_message ?? message.ircMessage)

  let retiredInBotChat = false
  let retiredOutsideBotChat = false
  let incomingDirect: SingleMessageBaseFacts['incomingDirect'] = null
  let workRequest: SingleMessageBaseFacts['workRequest'] = null
  let hasExplicitBotReply = false
  let hasCompletedNonEmptyAnswer = false

  if (message.role === 'user') {
    retiredInBotChat = isRetiredBotRelay(message.content, true)
    retiredOutsideBotChat = isRetiredBotRelay(message.content, false)
    const incoming = botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message)
    if (incoming) {
      const header = parseBotDirectPromptHeader(message.content)
      incomingDirect = {
        messageId: incoming.messageId,
        senderBotId: incoming.senderBotId,
        senderName: header?.senderName,
      }
    }
    const systemTurn = parseBotSystemTurnMessage(message.content)
    if (systemTurn?.kind === 'work_request') {
      const reqId = parseBotWorkRequestId(message.content)
        ?? ((message.id.startsWith('msg_peer_') || message.id.startsWith('msg_ord_')) ? message.id : undefined)
      if (reqId) {
        workRequest = {
          reqId,
          alsoMessageId: message.id !== reqId && (message.id.startsWith('msg_peer_') || message.id.startsWith('msg_ord_')),
          target: {
            ...(systemTurn.sourceConversationId ? { sourceConversationId: systemTurn.sourceConversationId } : {}),
            senderName: systemTurn.senderName,
            ...(systemTurn.subject ? { subject: systemTurn.subject } : {}),
          },
          isQuestion: systemTurn.purpose === 'question',
          sourceConversationId: systemTurn.sourceConversationId,
          senderName: systemTurn.senderName,
        }
      }
    }
  } else if (message.role === 'assistant') {
    for (const tool of toolCalls) {
      const call = kivioMcpInvocation(tool)
      if (call?.name === 'bot_send' && call.args.action === 'reply') {
        hasExplicitBotReply = true
        break
      }
    }
    const outcome = message.stream_outcome ?? message.streamOutcome
    if (!outcome || outcome === 'completed') {
      const text = messageBodyText(message).trim()
      hasCompletedNonEmptyAnswer = text.length > 0 && text !== 'NO_REPLY'
    }
  }

  const directReceipts: SingleMessageBaseFacts['directReceipts'] = []
  const artifacts: Array<[string, ChatToolArtifact]> = []
  for (const tool of toolCalls) {
    const receipt = directMessageReceipt(tool)
    if (receipt) {
      directReceipts.push({
        id: receipt.reference.messageId,
        recipientBotId: receipt.reference.recipientBotId,
        peerName: receipt.peerName,
        silent: Boolean(receipt.silent),
        toolId: toolRecordId(tool),
      })
    }
    for (const artifact of tool.artifacts ?? []) {
      const id = artifactId(artifact)
      if (id) artifacts.push([id, artifact])
    }
  }
  for (const artifact of message.artifacts ?? []) {
    const id = artifactId(artifact)
    if (id) artifacts.push([id, artifact])
  }

  const computed: SingleMessageBaseFacts = {
    hasSubagentTimeline,
    hasSubagentWork,
    isSubagentResult,
    isIrc,
    retiredInBotChat,
    retiredOutsideBotChat,
    incomingDirect,
    workRequest,
    hasExplicitBotReply,
    hasCompletedNonEmptyAnswer,
    directReceipts,
    artifacts,
  }
  singleMessageBaseFactsCache.set(message, computed)
  return computed
}

const EMPTY_NAVIGATOR_NODE_IDS: string[] = []
const EMPTY_OUTLINE_ITEMS: MarkdownHeadingOutlineItem[] = []

type NavigatorNavSnapshot = {
  activeNavigatorNodeId: string | null
  visibleNavigatorNodeIds: string[]
}

type NavigatorOutlineSnapshot = {
  activeOutlineOwnerId: string | null
  activeOutlineAnchorId: string | null
  activeOutlineItems: MarkdownHeadingOutlineItem[]
  hasHeadingNavigator: boolean
}

function createNavigatorOverlayStore() {
  const navListeners = new Set<() => void>()
  const outlineListeners = new Set<() => void>()
  const outlineSources = new Map<string, OutlineSourceRecord>()
  let outlineItemsByOwner = new Map<string, MarkdownHeadingOutlineItem[]>()
  let byAnchor = new Map<string, MarkdownHeadingOutlineItem>()
  let lastBySource = new Map<string, MarkdownHeadingOutlineItem>()
  let multiHeadingOwnerCount = 0
  let navSnapshot: NavigatorNavSnapshot = {
    activeNavigatorNodeId: null,
    visibleNavigatorNodeIds: EMPTY_NAVIGATOR_NODE_IDS,
  }
  let outlineSnapshot: NavigatorOutlineSnapshot = {
    activeOutlineOwnerId: null,
    activeOutlineAnchorId: null,
    activeOutlineItems: EMPTY_OUTLINE_ITEMS,
    hasHeadingNavigator: false,
  }

  const emitNav = () => {
    for (const listener of navListeners) listener()
  }

  const emitOutline = () => {
    for (const listener of outlineListeners) listener()
  }

  const recomputeActiveOutline = (
    ownerId: string | null,
    anchorId: string | null,
    forceEmit = false,
  ) => {
    const items = ownerId ? (outlineItemsByOwner.get(ownerId) ?? EMPTY_OUTLINE_ITEMS) : EMPTY_OUTLINE_ITEMS
    const hasHeading = Boolean(ownerId && items.length >= 2)
    if (
      !forceEmit
      && outlineSnapshot.activeOutlineOwnerId === ownerId
      && outlineSnapshot.activeOutlineAnchorId === anchorId
      && outlineSnapshot.activeOutlineItems === items
      && outlineSnapshot.hasHeadingNavigator === hasHeading
    ) {
      return
    }
    outlineSnapshot = {
      activeOutlineOwnerId: ownerId,
      activeOutlineAnchorId: anchorId,
      activeOutlineItems: items,
      hasHeadingNavigator: hasHeading,
    }
    emitOutline()
  }

  const rebuildOutlineIndex = () => {
    const nextByOwner = new Map<string, MarkdownHeadingOutlineItem[]>()
    for (const source of outlineSources.values()) {
      const current = nextByOwner.get(source.ownerMessageId)
      if (current) current.push(...source.items)
      else nextByOwner.set(source.ownerMessageId, [...source.items])
    }
    const nextByAnchor = new Map<string, MarkdownHeadingOutlineItem>()
    const nextLastBySource = new Map<string, MarkdownHeadingOutlineItem>()
    let nextMultiCount = 0
    for (const items of nextByOwner.values()) {
      if (items.length >= 2) nextMultiCount++
      for (const item of items) {
        nextByAnchor.set(item.anchorId, item)
        nextLastBySource.set(encodeURIComponent(item.sourceId), item)
      }
    }
    outlineItemsByOwner = nextByOwner
    byAnchor = nextByAnchor
    lastBySource = nextLastBySource
    multiHeadingOwnerCount = nextMultiCount
    if (outlineSnapshot.activeOutlineOwnerId !== null) {
      recomputeActiveOutline(outlineSnapshot.activeOutlineOwnerId, outlineSnapshot.activeOutlineAnchorId)
    }
  }

  return {
    subscribeNav(listener: () => void) {
      navListeners.add(listener)
      return () => { navListeners.delete(listener) }
    },
    subscribeOutline(listener: () => void) {
      outlineListeners.add(listener)
      return () => { outlineListeners.delete(listener) }
    },
    getNavSnapshot: () => navSnapshot,
    getOutlineSnapshot: () => outlineSnapshot,
    hasOutlineSources: () => outlineSources.size > 0,
    hasMultiHeadingOwners: () => multiHeadingOwnerCount > 0,
    getOutlineItemsForOwner: (ownerId: string) => outlineItemsByOwner.get(ownerId) ?? EMPTY_OUTLINE_ITEMS,
    getHeadingByAnchor: (id: string) => byAnchor.get(id),
    getLastHeadingByEncodedSource: (encoded: string) => lastBySource.get(encoded),
    getActiveOutlineOwnerId: () => outlineSnapshot.activeOutlineOwnerId,
    setActiveNavigatorNode(nodeId: string | null) {
      if (navSnapshot.activeNavigatorNodeId === nodeId) return
      navSnapshot = { ...navSnapshot, activeNavigatorNodeId: nodeId }
      emitNav()
    },
    setVisibleNavigatorNodes(nodeIds: string[]) {
      const prev = navSnapshot.visibleNavigatorNodeIds
      if (prev.length === nodeIds.length && prev.every((id, index) => id === nodeIds[index])) return
      navSnapshot = { ...navSnapshot, visibleNavigatorNodeIds: nodeIds.length === 0 ? EMPTY_NAVIGATOR_NODE_IDS : nodeIds }
      emitNav()
    },
    setActiveOutline(ownerId: string | null, anchorId: string | null) {
      recomputeActiveOutline(ownerId, anchorId)
    },
    setActiveOutlineAnchor(anchorId: string | null) {
      recomputeActiveOutline(outlineSnapshot.activeOutlineOwnerId, anchorId)
    },
    updateOutlineSource(update: MarkdownOutlineSourceUpdate): boolean {
      const existing = outlineSources.get(update.sourceId)
      if (update.items == null) {
        if (!existing) return false
        outlineSources.delete(update.sourceId)
        rebuildOutlineIndex()
        return false
      }
      if (
        existing
        && existing.ownerMessageId === update.ownerMessageId
        && sameOutlineItems(existing.items, update.items)
      ) {
        return false
      }
      outlineSources.set(update.sourceId, {
        ownerMessageId: update.ownerMessageId,
        sourceId: update.sourceId,
        items: update.items,
      })
      rebuildOutlineIndex()
      return multiHeadingOwnerCount > 0
    },
  }
}

type NavigatorOverlayStore = ReturnType<typeof createNavigatorOverlayStore>

const ConnectedChatHeadingOutline = memo(function ConnectedChatHeadingOutline({
  store,
  listRootRef,
  conversationId,
  onNavigate,
}: {
  store: NavigatorOverlayStore
  listRootRef: RefObject<HTMLDivElement | null>
  conversationId: string | null | undefined
  onNavigate: (item: MarkdownHeadingOutlineItem) => void
}) {
  const snap = useSyncExternalStore(store.subscribeOutline, store.getOutlineSnapshot)
  useLayoutEffect(() => {
    const el = listRootRef.current
    if (!el) return
    if (snap.hasHeadingNavigator) el.setAttribute('data-has-heading-navigator', 'true')
    else el.removeAttribute('data-has-heading-navigator')
    return () => { el.removeAttribute('data-has-heading-navigator') }
  }, [listRootRef, snap.hasHeadingNavigator])
  if (!snap.activeOutlineOwnerId || snap.activeOutlineItems.length < 2) return null
  return (
    <ChatHeadingOutline
      conversationId={conversationId}
      items={snap.activeOutlineItems}
      activeAnchorId={snap.activeOutlineAnchorId}
      onNavigate={onNavigate}
    />
  )
})

const ConnectedMessageNavigator = memo(function ConnectedMessageNavigator({
  store,
  nodes,
  onBrowse,
  onNavigate,
}: {
  store: NavigatorOverlayStore
  nodes: MessageNavigatorNode[]
  onBrowse: () => void
  onNavigate: (node: MessageNavigatorNode) => void
}) {
  const snap = useSyncExternalStore(store.subscribeNav, store.getNavSnapshot)
  return (
    <MessageNavigator
      nodes={nodes}
      onBrowse={onBrowse}
      activeNodeId={snap.activeNavigatorNodeId}
      visibleNodeIds={snap.visibleNavigatorNodeIds}
      onNavigate={onNavigate}
    />
  )
})

function syncVirtualizerDomPositions(
  instance: Virtualizer<HTMLDivElement, HTMLDivElement>,
  sizerEl: HTMLDivElement | null,
  tailWrapEl: HTMLDivElement | null,
): void {
  const totalPx = `${instance.getTotalSize()}px`
  if (sizerEl && sizerEl.style.height !== totalPx) {
    sizerEl.style.height = totalPx
  }
  const virtualItems = instance.getVirtualItems()
  let fallbackByIndex: Map<number, HTMLElement> | null = null
  for (const vItem of virtualItems) {
    let el: HTMLElement | undefined = instance.elementsCache.get(vItem.key)
    if (!(el instanceof HTMLElement) && tailWrapEl) {
      if (!fallbackByIndex) {
        fallbackByIndex = new Map()
        for (let i = 0; i < tailWrapEl.children.length; i++) {
          const child = tailWrapEl.children[i]
          if (!(child instanceof HTMLElement)) continue
          const rawIdx = child.dataset.chatRowIndex
          if (rawIdx !== undefined) fallbackByIndex.set(Number(rawIdx), child)
        }
      }
      el = fallbackByIndex.get(vItem.index)
    }
    if (el instanceof HTMLElement) {
      const topPx = `${vItem.start}px`
      if (el.style.top !== topPx) el.style.top = topPx
    }
  }
}

const baseMessageProjectionCache = new WeakMap<readonly ChatMessage[], CachedBaseMessageProjection>()
const EMPTY_WORK_DISCLOSURE_MAP: ReadonlyMap<string, TurnWorkDisclosure> = new Map()
const EMPTY_STRING_SET: ReadonlySet<string> = new Set()

// Read the committed DOM before the virtualizer removes departing rows. This
// also sees a newly mounted iframe whose document has not finished loading.
function retainedHtmlIndexes(
  root: HTMLElement | null,
  retention: { layoutKey: string; lastSeen: WeakMap<Element, number> },
  indexByKey: ReadonlyMap<string, number>,
  range: Range,
) {
  if (root?.dataset.chatLayoutKey !== retention.layoutKey) return []
  const frames = root.getElementsByClassName('chat-published-html-frame')
  const candidates: Array<{ index: number; count: number; seen: number }> = []
  const now = performance.now()
  for (let i = 0; i < frames.length;) {
    const row = frames[i].closest<HTMLElement>('[data-chat-row-key]')
    if (!row) { i++; continue }
    const count = row.getElementsByClassName('chat-published-html-frame').length
    i += count
    const index = indexByKey.get(row.dataset.chatRowKey ?? '')
    if (index === undefined || count > MAX_RETAINED_HTML_FRAMES) continue
    const seen = index >= range.startIndex && index <= range.endIndex ? now : retention.lastSeen.get(row) ?? now
    retention.lastSeen.set(row, seen)
    candidates.push({ index, count, seen })
  }
  candidates.sort((a, b) => b.seen - a.seen)
  let remaining = MAX_RETAINED_HTML_FRAMES
  const retained: number[] = []
  for (const { index, count } of candidates) {
    if (count > remaining) continue
    retained.push(index)
    remaining -= count
    if (!remaining) break
  }
  return retained
}




// 历史窗口按行虚拟化；离开挂载范围的气泡只为最近使用的 HTML 页面保留少量实例。
type HistoryRenderItem =
  | { kind: 'spacer'; key: 'padding-top' | 'padding-bottom'; size: number }
  | { kind: 'message'; key: string; message: ChatMessage; sentModels?: GroupModelLabel[]; estimatedWorkDurationMs?: number }
  | { kind: 'group'; key: string; groupId: string; messages: ChatMessage[] }
  | { kind: 'agent-handoff'; key: string; handoff: NonNullable<Conversation['agent_handoffs']>[number]; pending: boolean }
  | { kind: 'fork-origin'; key: string; sourceId: string; title: string }
  | { kind: 'interruption'; key: string; message: ChatMessage }
  | { kind: 'compaction-divider'; key: string; boundary: CompactionBoundaryView }
  | { kind: 'compaction-summary'; key: string; boundary: CompactionBoundaryView }
  | { kind: 'context-clear-divider'; key: string; boundary: ContextClearBoundaryView; animate: boolean }

type LiveBubbleState = {
  messageStreaming: boolean
  markdownStreaming: boolean
  /** 冻结帧里关掉思考态；是否正在思考由气泡自己从快照读。 */
  reasoningLive: boolean
}

type LiveRenderItem =
  | { kind: 'live-group'; key: string; groupId: string }
  | {
    kind: 'streaming'
    key: string
    /** 已知真实消息 id 时用它，右键菜单 / 导航能定位；行 key 仍是 liveRowKey。 */
    messageId: string
    live: LiveBubbleState
  }

type RenderItem = HistoryRenderItem | LiveRenderItem
  | { kind: 'error'; key: 'error'; degraded?: DegradedAnswer; retryMessageId: string | null }

function readingRowKey(item: RenderItem): string {
  if (item.kind === 'message') return item.message.id
  if (item.kind === 'streaming') return item.messageId
  if (item.kind === 'group' || item.kind === 'live-group') return readingGroupRowKey(item.groupId)
  return item.key
}

function rowRevision(item: RenderItem, messageRevision: (message: ChatMessage) => string): string {
  if (item.kind === 'message') {
    return `${readingRowKey(item)}:${messageRevision(item.message)}`
  }
  if (item.kind === 'group') {
    return `${readingRowKey(item)}:${item.messages.map((message) => [
      message.id,
      message.provider_id ?? message.providerId ?? '',
      message.model ?? '',
      messageRevision(message),
    ].join(':')).join('|')}`
  }
  return item.key
}

function measurementKey(item: RenderItem): string {
  return rowRevision(item, chatMessageLayoutRevision)
}

function streamErrorDegraded(error: string, t: I18n): DegradedAnswer {
  const normalized = error.toLowerCase()
  const kind: DegradedAnswer['kind'] =
    normalized.includes('stream_read_error')
      || normalized.includes('timeout')
      || normalized.includes('timed out')
      || normalized.includes('deadline exceeded')
      || normalized.includes('deadline_exceeded')
      || normalized.includes('连接')
      || normalized.includes('网络')
      || normalized.includes('without terminal')
      || normalized.includes('stream ended')
      ? 'timeout'
      : normalized.includes('context') || normalized.includes('上下文')
        ? 'context_overflow'
        : /\brate[\s_-]*limit(?:ed|ing|s)?(?=[^a-z0-9]|$)|\bquota\b|\b429\b|too many requests|限流|配额/.test(normalized)
          ? 'rate_limited'
          : 'unknown'
  const reason = kind === 'timeout'
    ? t.chatMsgStreamDisconnected
    : t.chatMsgReplyFailed
  return { kind, reason, detail: error, text: reason }
}

// R8（多模型一问多答）：多答组的「本次所发模型」列表，渲染在该组对应 user 消息顶部。
type GroupModelLabel = { providerId: string | null; model: string | null }

function collectSentModelsByGroup(
  folded: ReturnType<typeof foldMessageGroups>,
): Map<string, GroupModelLabel[]> {
  const map = new Map<string, GroupModelLabel[]>()
  for (const item of folded) {
    if (item.type === 'group') {
      map.set(
        item.groupId,
        item.messages.map((m) => ({
          providerId: m.provider_id ?? m.providerId ?? null,
          model: m.model ?? null,
        })),
      )
    }
  }
  return map
}

function appendInterruptionItem(list: HistoryRenderItem[], message: ChatMessage): void {
  const outcome = message.stream_outcome ?? message.streamOutcome
  if (outcome === 'cancelled' || outcome === 'interrupted') {
    list.push({ kind: 'interruption', key: `interrupted-${message.id}`, message })
  }
}

function computeEstimatedWorkDurationMs(
  message: ChatMessage,
  previous: ChatMessage | undefined,
  beforeGap?: ReadonlySet<string> | null,
): number | undefined {
  if (
    message.role === 'assistant'
    && message.run_duration_ms == null
    && (message.run_entry ?? message.runEntry) === 'send'
    && (message.stream_outcome ?? message.streamOutcome) === 'completed'
    && previous?.role === 'user'
    && previous.timestamp > 0
    && !(previous.group_id ?? previous.groupId)
    && !(previous.irc_message ?? previous.ircMessage)
    && (!beforeGap || beforeGap.has(previous.id) === beforeGap.has(message.id))
  ) {
    const elapsed = (message.timestamp - previous.timestamp) * 1000
    if (Number.isFinite(elapsed) && elapsed > 0) return elapsed
  }
  return undefined
}

// 列表本体只关心流式快照里「边沿才变」的这几项；正文逐帧变化由 MessageRowBubble 自己订阅。
type LiveStreamEdges = { messageId: string | null; hasSubagentWork: boolean; injectionIds: string }

let cachedLiveEdgeTools: {
  toolCalls: ConversationStreamSnapshot['toolCalls']
  hasTaskTool: boolean
  injectionIds: string
} | null = null
let cachedLiveEdgeSegments: {
  segments: ConversationStreamSnapshot['segments']
  prefixHasSubagent: boolean
  hasSubagent: boolean
} | null = null

function selectLiveStreamEdges(snapshot: ConversationStreamSnapshot): LiveStreamEdges {
  let toolFacts = cachedLiveEdgeTools
  if (!toolFacts || toolFacts.toolCalls !== snapshot.toolCalls) {
    const injectionParts: string[] = []
    let hasTaskTool = false
    for (const tool of snapshot.toolCalls) {
      if (!hasTaskTool && isNativeTaskToolCall(tool)) hasTaskTool = true
      const steer = userSteerId(tool)
      if (steer) injectionParts.push(steer)
      const followUp = userFollowUpId(tool)
      if (followUp) injectionParts.push(followUp)
    }
    toolFacts = {
      toolCalls: snapshot.toolCalls,
      hasTaskTool,
      injectionIds: injectionParts.join('\0'),
    }
    cachedLiveEdgeTools = toolFacts
  }

  let hasSegmentSubagent = false
  if (!toolFacts.hasTaskTool) {
    const segs = snapshot.segments
    const prev = cachedLiveEdgeSegments
    if (prev && prev.segments === segs) {
      hasSegmentSubagent = prev.hasSubagent
    } else {
      let prefixMatches = Boolean(prev && segs.length >= 2 && segs.length === prev.segments.length)
      if (prefixMatches && prev) {
        for (let i = 0; i < segs.length - 1; i++) {
          if (segs[i] !== prev.segments[i]) {
            prefixMatches = false
            break
          }
        }
      }
      if (prefixMatches && prev) {
        const prefixHasSubagent = prev.prefixHasSubagent
        hasSegmentSubagent = prefixHasSubagent || isSubagentTimelineSegment(segs[segs.length - 1])
        cachedLiveEdgeSegments = {
          segments: segs,
          prefixHasSubagent,
          hasSubagent: hasSegmentSubagent,
        }
      } else {
        let prefixHasSubagent = false
        for (let i = 0; i < segs.length - 1; i++) {
          if (isSubagentTimelineSegment(segs[i])) {
            prefixHasSubagent = true
            break
          }
        }
        hasSegmentSubagent = prefixHasSubagent || (segs.length > 0 && isSubagentTimelineSegment(segs[segs.length - 1]))
        cachedLiveEdgeSegments = {
          segments: segs,
          prefixHasSubagent,
          hasSubagent: hasSegmentSubagent,
        }
      }
    }
  }

  return {
    messageId: snapshot.messageId ?? null,
    hasSubagentWork: toolFacts.hasTaskTool || hasSegmentSubagent,
    injectionIds: toolFacts.injectionIds,
  }
}

function sameLiveStreamEdges(a: LiveStreamEdges, b: LiveStreamEdges): boolean {
  return a.messageId === b.messageId && a.hasSubagentWork === b.hasSubagentWork
    && a.injectionIds === b.injectionIds
}

/**
 * 历史行与流式行共用的气泡位置。两者必须是同一个组件类型：回答落库时 React 原地换 props，
 * 不重挂 MessageBubble（展开状态、已渲染的 Markdown、已加载的图片都留着）。
 *
 * 流式正文在这里订阅，而不是在 MessageList：每个 token 只重渲这一行，列表本体
 * （虚拟列表、导航、其余所有行）不跟着逐帧重渲、重测。
 */
const EMPTY_LIVE_ARTIFACTS: ChatToolArtifact[] = []

const MessageRowBubble = memo(function MessageRowBubble({
  message,
  live = null,
  ...bubbleProps
}: Omit<ComponentProps<typeof MessageBubble>, 'message'> & {
  message?: ChatMessage
  live?: LiveBubbleState | null
}) {
  const isLive = live !== null
  const snapshot = useLiveStreamSnapshot(isLive)
  const { notifyContentGrowth } = useContext(ScrollFollowingContext)
  const liveMessage = useMemo<ChatMessage | null>(() => (isLive ? {
    id: snapshot.messageId || 'streaming-assistant',
    stream_outcome: snapshot.streamOutcome,
    role: 'assistant',
    content: snapshot.content,
    reasoning: snapshot.reasoning || undefined,
    artifacts: EMPTY_LIVE_ARTIFACTS,
    tool_calls: snapshot.toolCalls,
    segments: snapshot.segments,
    timestamp: Math.floor(Date.now() / 1000),
  } : null), [
    isLive,
    snapshot.messageId,
    snapshot.streamOutcome,
    snapshot.content,
    snapshot.reasoning,
    snapshot.toolCalls,
    snapshot.segments,
  ])
  // ResizeObserver 是钉底主路径；它未投递时（高度在同一帧已变）补一次。
  useLayoutEffect(() => {
    if (liveMessage) notifyContentGrowth()
  }, [liveMessage, notifyContentGrowth])

  if (live && liveMessage) {
    return (
      <MessageBubble
        {...bubbleProps}
        message={liveMessage}
        messageStreaming={live.messageStreaming}
        cliConnectingAgent={snapshot.cliConnectingAgent}
        markdownStreaming={live.markdownStreaming}
        reasoningStreaming={live.reasoningLive && snapshot.reasoningStreaming}
        reasoningDurationMs={snapshot.reasoningDurationMs}
        reasoningDurationMsBySegmentId={snapshot.reasoningDurationMsBySegmentId}
      />
    )
  }
  return message ? <MessageBubble {...bubbleProps} message={message} /> : null
})

function MessageListBase({
  density = 'default',
  waitingForBackgroundTasks = false,
  conversationId,
  messages: storedMessages,
  agentHandoffs,
  externalHistory,
  forkOrigin,
  onOpenConversation,
  pendingInjections,
  canInsertQueuedMessage,
  onInsertQueuedMessage,
  onRemoveQueuedMessage,
  onRestoreQueuedMessage,
  renderRequestId = 0,
  onInitialRender,
  agentPlanState = null,
  assistantStreamStatsByMessageId = {},
  onUpdateMessage,
  onRegenerateMessage,
  onReplyWithModel,
  sessionProviderId = '',
  sessionModel = '',
  onForkMessage,
  onRewindMessage,
  onDeleteMessage,
  messageDeleteLabel,
  onSaveMessageToNote,
  onExecuteAgentPlan,
  groupSelections,
  onSetGroupSelection,
  contextState = null,
  compactionInProgress = false,
  animateClearBoundaryId = null,
  lang = 'zh',
  botId = null,
  focusMessageId = null,
  focusReasoning = false,
  onFocusMessageHandled,
  historyGap,
  historyStart = 0,
  historyDirectory: windowDirectory = EMPTY_HISTORY_DIRECTORY,
  historyRevision,
  historyTurnCount,
  historyArtifacts = EMPTY_HISTORY_ARTIFACTS,
  onLoadHistory,
  historyLoadError,
  onFocusHistoryMessage,
}: MessageListProps) {
  const delegationProjection = useDelegationProjection(conversationId ?? null)
  // The turn rail reads its full directory only when the reader uses it. Keep
  // the window anchors available while a request is pending or superseded.
  const [railInterest, setRailInterest] = useState<string | null>(null)
  const [directory, setDirectory] = useState<{
    id: string; revision: number; entries: NonNullable<Conversation['history_directory']>
  }>()
  const completeDirectory = directory && directory.id === conversationId && directory.revision === historyRevision
    ? directory.entries : undefined
  const historyDirectory = completeDirectory ?? windowDirectory
  const paged = Boolean(historyGap || historyStart > 0)
  const openRail = useCallback(() => setRailInterest(conversationId ?? null), [conversationId])
  useEffect(() => {
    if (!paged || !conversationId || railInterest !== conversationId
      || historyRevision === undefined || completeDirectory) return
    let current = true
    void chatApi.getConversationDirectory(conversationId).then(result => {
      if (!current) return
      if (result.revision === historyRevision) {
        setDirectory({ id: conversationId, revision: result.revision, entries: result.history_directory })
      } else {
        setRailInterest(null)
      }
    }).catch((error: unknown) => {
      if (!current) return
      setRailInterest(null)
      notifyError(error instanceof Error ? error.message : String(error))
    })
    return () => { current = false }
  }, [completeDirectory, conversationId, historyRevision, paged, railInterest])
  // Subagent reports enter model context; their visible results live in task cards.
  // Match the reserved receipt identity, not quoted report text in ordinary messages.
  const baseProjection = useMemo<CachedBaseMessageProjection>(() => {
    const normalizedBotId = botId ?? null
    const cached = baseMessageProjectionCache.get(storedMessages)
    if (cached && cached.botId === normalizedBotId && cached.historyArtifacts === historyArtifacts) {
      return cached
    }
    const inBotChat = Boolean(normalizedBotId)
    const seenIncomingDirectIds = new Set<string>()
    let hasSubagentWorkInHistory = false
    const visibleMessages: ChatMessage[] = []
    const visibleFacts: SingleMessageBaseFacts[] = []
    for (const message of storedMessages) {
      const facts = getSingleMessageBaseFacts(message)
      if (!hasSubagentWorkInHistory && facts.hasSubagentWork) {
        hasSubagentWorkInHistory = true
      }
      if (facts.isSubagentResult) continue
      if (message.role === 'user') {
        if (inBotChat ? facts.retiredInBotChat : facts.retiredOutsideBotChat) continue
        const directId = facts.incomingDirect?.messageId
        if (directId) {
          if (seenIncomingDirectIds.has(directId)) continue
          seenIncomingDirectIds.add(directId)
        }
      }
      if (facts.isIrc && !facts.hasSubagentTimeline) continue
      visibleMessages.push(message)
      visibleFacts.push(facts)
    }

    const messageIndexById = new Map<string, number>()
    const historyAssistantIds: string[] = []
    const historyGroupIds: string[] = []
    const seenHistoryGroupIds = new Set<string>()
    const owners = new Map<string, { messageId: string; toolId: string }>()
    const replyTargets = new Map<string, { peerBotId?: string; peerName?: string }>()
    const workTargets = new Map<string, { sourceConversationId?: string; senderName: string; subject?: string }>()
    const artifacts = new Map(historyArtifacts.map(artifact => [artifactId(artifact), artifact]))

    const settledAutoWorkReplies = new Map<string, BotWorkReplyReceiptData>()
    const liveAutoWorkReplies = new Map<string, BotWorkReplyReceiptData>()
    let activeQuestion: { requestId: string; sourceConversationId?: string; senderName: string } | null = null
    let hasExplicitReply = false
    let lastCompletedAnswerId: string | null = null
    const flushQuestion = (includeSettledTail: boolean) => {
      if (activeQuestion && !hasExplicitReply && lastCompletedAnswerId) {
        const receipt: BotWorkReplyReceiptData = {
          resource: 'bot-work-reply',
          requestId: activeQuestion.requestId,
          ...(activeQuestion.sourceConversationId ? { targetConversationId: activeQuestion.sourceConversationId } : {}),
          targetConversationTitle: activeQuestion.senderName,
        }
        settledAutoWorkReplies.set(lastCompletedAnswerId, receipt)
        if (!includeSettledTail) liveAutoWorkReplies.set(lastCompletedAnswerId, receipt)
      }
      activeQuestion = null
      hasExplicitReply = false
      lastCompletedAnswerId = null
    }

    for (let visibleIndex = 0; visibleIndex < visibleMessages.length; visibleIndex++) {
      const message = visibleMessages[visibleIndex]
      const facts = visibleFacts[visibleIndex]
      messageIndexById.set(message.id, visibleIndex)
      if (message.role === 'assistant') {
        historyAssistantIds.push(message.id)
        const groupId = message.group_id ?? message.groupId
        if (groupId && !seenHistoryGroupIds.has(groupId)) {
          seenHistoryGroupIds.add(groupId)
          historyGroupIds.push(groupId)
        }
      }
      if (message.role === 'user') {
        flushQuestion(false)
        if (facts.incomingDirect) {
          replyTargets.set(facts.incomingDirect.messageId, {
            peerBotId: facts.incomingDirect.senderBotId,
            peerName: facts.incomingDirect.senderName,
          })
        }
        if (facts.workRequest) {
          workTargets.set(facts.workRequest.reqId, facts.workRequest.target)
          if (facts.workRequest.alsoMessageId) {
            workTargets.set(message.id, facts.workRequest.target)
          }
          if (facts.workRequest.isQuestion) {
            activeQuestion = {
              requestId: facts.workRequest.reqId,
              sourceConversationId: facts.workRequest.sourceConversationId,
              senderName: facts.workRequest.senderName,
            }
          }
        }
      } else if (message.role === 'assistant' && activeQuestion) {
        if (facts.hasExplicitBotReply) hasExplicitReply = true
        if (facts.hasCompletedNonEmptyAnswer) lastCompletedAnswerId = message.id
      }

      for (const receipt of facts.directReceipts) {
        if (!replyTargets.has(receipt.id)) {
          replyTargets.set(receipt.id, {
            peerBotId: receipt.recipientBotId,
            peerName: receipt.peerName,
          })
        }
        if (!receipt.silent && !owners.has(receipt.id)) {
          owners.set(receipt.id, { messageId: message.id, toolId: receipt.toolId })
        }
      }
      for (const [id, artifact] of facts.artifacts) {
        artifacts.set(id, artifact)
      }
    }
    flushQuestion(true)

    const computed: CachedBaseMessageProjection = {
      botId: normalizedBotId,
      historyArtifacts,
      messages: visibleMessages,
      messageIndexById,
      historyAssistantIds,
      historyGroupIds,
      hasSubagentWorkInHistory,
      botDirectReceiptOwners: owners,
      botDirectReplyTargets: replyTargets,
      botWorkRequestTargets: workTargets,
      conversationArtifactsById: artifacts,
      settledAutoWorkReplies,
      liveAutoWorkReplies,
    }
    baseMessageProjectionCache.set(storedMessages, computed)
    return computed
  }, [botId, historyArtifacts, storedMessages])
  const {
    messages,
    botDirectReceiptOwners,
    botDirectReplyTargets,
    botWorkRequestTargets,
    conversationArtifactsById,
  } = baseProjection
  useChatPerfRenderProbe('MessageList', {
    conversationId,
    messages: messages.length,
  })
  // 流式正文由 MessageRowBubble 订阅；列表本体只订阅边沿状态，不随每个 token 重渲。
  const coarse = useStreamCoarse()
  const liveEdges = useStreamSelector(selectLiveStreamEdges, sameLiveStreamEdges)
  const liveMessageId = liveEdges.messageId
  // 多答组实时流：列表本体仅订阅结构边界（组 ID 与列身份变化），逐帧正文 delta 留在活跃 MessageGroup 内。
  const liveGroupStructureKey = useLiveGroupStructureKey(conversationId)
  const liveGroup = conversationId && liveGroupStructureKey ? getActiveGroup(conversationId) : undefined
  // Group column objects are mutated in place for every stream delta. Only model
  // identity changes should rebuild historical rows; content deltas stay in the
  // dedicated live-group row.
  const liveGroupModelsKey = liveGroup
    ? `${liveGroup.groupId}\0${liveGroup.columns
      .map((column) => `${column.providerId ?? ''}:${column.model ?? ''}`)
      .join('\0')}`
    : ''
  const liveGroupId = liveGroup?.groupId ?? null
  const liveGroupColumns = liveGroup?.columns
  const liveGroupModels = useMemo(() => (
    liveGroupId && liveGroupColumns
      ? {
        key: liveGroupModelsKey,
        groupId: liveGroupId,
        labels: liveGroupColumns.map((column) => ({
          providerId: column.providerId,
          model: column.model,
        })),
      }
      : null
  ), [liveGroupColumns, liveGroupId, liveGroupModelsKey])
  const streaming = coarse.streaming
  const streamFrozen = coarse.streamFrozen
  const liveRowActive = streaming || streamFrozen
  const backgroundWait = liveRowActive ? undefined
    : waitingForBackgroundTasks ? 'subagent'
      : delegationProjection.children.some(child => isDelegationPending(child.status)) ? 'delegation' : undefined

  const autoWorkReplies = liveRowActive ? baseProjection.liveAutoWorkReplies : baseProjection.settledAutoWorkReplies

  const error = coarse.streamError

  // 恢复中的 Kivio Agent 会同时有两份状态：后端为崩溃恢复写入的 interrupted
  // assistant 草稿，以及协议快照驱动的实时预览。它们共用同一个 messageId；实时
  // 气泡存在时，历史侧不能再把同 id 的消息挂出来，否则整轮回答会显示两次。
  const historyMessages = useMemo(() => {
    if (!streaming && !streamFrozen) return messages
    const activeMessageIds = new Set<string>()
    if (liveMessageId) activeMessageIds.add(liveMessageId)
    if (liveGroup && (streaming || streamFrozen)) {
      for (const column of liveGroup.columns) {
        if (!column.messageId.startsWith('pending-')) activeMessageIds.add(column.messageId)
      }
    }
    if (activeMessageIds.size === 0) return messages
    return messages.filter((message) => !activeMessageIds.has(message.id))
  }, [liveGroup, messages, liveMessageId, streamFrozen, streaming])

  const beforeGap = useMemo(() => historyGap
    ? new Set(storedMessages.slice(0, historyGap.start - historyStart).map(message => message.id))
    : null, [historyGap, historyStart, storedMessages])
  const [turnWorkOverrides, setTurnWorkOverrides] = useState<ReadonlyMap<string, boolean>>(() => new Map())
  const [temporaryTurnWork, setTemporaryTurnWork] = useState<{ conversationId: typeof conversationId; key: string } | null>(null)
  const [liveTransitionReading, setLiveTransitionReading] = useState<{
    conversationId: typeof conversationId; position: ChatReadingPosition | null
  } | null>(null)
  const liveHasSubagentWork = liveRowActive && !liveGroupId && liveEdges.hasSubagentWork
  const { workByMessageId, liveTurnWork } = useMemo(() => {
    if (!baseProjection.hasSubagentWorkInHistory && !liveHasSubagentWork) {
      return { workByMessageId: EMPTY_WORK_DISCLOSURE_MAP, liveTurnWork: undefined }
    }
    const visible = new Set(historyMessages.map(message => message.id))
    const workByMessageId = new Map<string, TurnWorkDisclosure>()
    let liveTurnWork: TurnWorkDisclosure | undefined
    let userId: string | undefined
    let multiModel = false
    let hasSubagentWork = false
    let rows: ChatMessage[] = []
    let lastAnswer: ChatMessage | undefined

    const addTurn = (current: boolean) => {
      const includeLive = current && liveRowActive && !liveGroupId
      if (!userId || multiModel || (current && liveGroupId)
        || (!hasSubagentWork && !(includeLive && liveHasSubagentWork))) return
      const key = JSON.stringify([conversationId, userId])
      const active = current && ((streaming && !streamFrozen) || waitingForBackgroundTasks)
      const choiceKey = includeLive || active ? `${key}:live` : key
      const open = temporaryTurnWork?.key === key || (turnWorkOverrides.get(choiceKey) ?? (active || rows.some(message =>
        (message.stream_outcome ?? message.streamOutcome) === 'cancelled')))
      const onOpenChange = (value: boolean) => {
        setTemporaryTurnWork(current => current?.key === key ? null : current)
        setTurnWorkOverrides(previous => new Map(previous).set(choiceKey, value))
      }
      const reveal = () => setTemporaryTurnWork({ conversationId, key })
      rows.forEach((message, index) => {
        const outcome = message.stream_outcome ?? message.streamOutcome
        workByMessageId.set(message.id, {
          active,
          open,
          showHeader: index === 0,
          foldAnswer: message.role === 'assistant' && !active && !includeLive && message !== lastAnswer
            && !hasExplicitOrSubstantiveAnswer(message)
            && (!outcome || outcome === 'completed'),
          onOpenChange,
          reveal,
        })
      })
      if (includeLive) liveTurnWork = { active, open, showHeader: rows.length === 0, foldAnswer: false, onOpenChange, reveal }
    }

    let previousBeforeGap = Boolean(beforeGap)
    for (const message of storedMessages) {
      if (previousBeforeGap && !beforeGap?.has(message.id)) {
        addTurn(false)
        userId = undefined
        previousBeforeGap = false
      }
      const lifecycle = message.segments?.some(isSubagentTimelineSegment) ?? false
      if (message.role === 'user') {
        addTurn(false)
        userId = message.id
        multiModel = Boolean(message.group_id ?? message.groupId)
        hasSubagentWork = lifecycle
        rows = lifecycle && visible.has(message.id) ? [message] : []
        lastAnswer = undefined
      } else if (message.role === 'assistant' && userId) {
        multiModel ||= Boolean(message.group_id ?? message.groupId)
        hasSubagentWork ||= lifecycle || message.id.startsWith('subagent-result-')
          || Boolean((message.tool_calls ?? message.toolCalls)?.some(isNativeTaskToolCall))
        if (visible.has(message.id)) {
          rows.push(message)
          if (!(message.irc_message ?? message.ircMessage)
            && (message.content.trim() || message.segments?.some(segment =>
              segment.kind === 'text' && segment.text?.trim()))) lastAnswer = message
        }
      }
    }
    addTurn(true)
    return { workByMessageId, liveTurnWork }
  }, [baseProjection.hasSubagentWorkInHistory, beforeGap, conversationId, historyMessages, liveGroupId, liveHasSubagentWork, liveRowActive,
    storedMessages, streamFrozen, streaming, temporaryTurnWork, turnWorkOverrides, waitingForBackgroundTasks])

  // A committed answer adopts its live key for both measurements and React
  // identity. Live and historical rows share a parent in renderTail below.
  // A discarded conversation render must not reset the committed list's row identities.
  // eslint-disable-next-line react-hooks/exhaustive-deps -- conversationId owns this mutable model's lifetime.
  const liveRowModel = useMemo(() => createLiveRowModel(), [conversationId])
  const { liveKey: liveRowKey } = liveRowModel.sync({
    conversationId,
    liveActive: liveRowActive,
    liveGroupId: liveGroup && liveRowActive ? liveGroup.groupId : null,
    preferredTwinId: liveMessageId,
    historyAssistantIds: baseProjection.historyAssistantIds,
    historyGroupIds: baseProjection.historyGroupIds,
  })
  const hasLiveAliases = liveRowModel.hasAliases()

  const scrollRef = useRef<HTMLDivElement | null>(null)
  // hook 需要通过 state 拿到元素以便重新绑定监听；virtualizer 需要 RefObject。回调 ref 同时喂两者。
  const [viewportEl, setViewportEl] = useState<HTMLDivElement | null>(null)
  const [contentEl, setContentEl] = useState<HTMLDivElement | null>(null)
  const setScrollEl = useCallback((el: HTMLDivElement | null) => {
    scrollRef.current = el
    setViewportEl(el)
  }, [])

  const committedRenderRequestRef = useRef(0)
  const openingDeadlineRef = useRef<{ conversationId: string; requestId: number; deadline: number } | null>(null)
  useLayoutEffect(() => {
    if (
      !contentEl
      || !viewportEl
      || !conversationId
      || renderRequestId <= 0
      || committedRenderRequestRef.current === renderRequestId
    ) return
    // 同一次打开的截止时间不随回调身份、DOM 绑定或组件重渲染延后。
    if (openingDeadlineRef.current?.conversationId !== conversationId
      || openingDeadlineRef.current.requestId !== renderRequestId) {
      openingDeadlineRef.current = {
        conversationId, requestId: renderRequestId, deadline: performance.now() + OPEN_SETTLE_MAX_MS,
      }
    }
    const deadline = openingDeadlineRef.current.deadline
    let cancelled = false
    let readyRaf: number | null = null
    let timeoutId: number | null = null
    let previousLayout = ''
    let stableFrames = 0
    let stableSince = performance.now()

    const completeNow = () => {
      if (cancelled || committedRenderRequestRef.current === renderRequestId) return
      committedRenderRequestRef.current = renderRequestId
      observer.disconnect()
      if (readyRaf !== null) cancelAnimationFrame(readyRaf)
      if (timeoutId !== null) window.clearTimeout(timeoutId)
      onInitialRender?.(conversationId, renderRequestId)
    }

    const completeIfReady = (): boolean => {
      const now = performance.now()
      if (now >= deadline) {
        completeNow()
        return true
      }
      const pendingMedia = [...contentEl.querySelectorAll('img')].some(image => !image.complete)
        || document.fonts?.status === 'loading'
      const pendingBlock = Boolean(contentEl.querySelector(NAVIGATOR_PENDING_SELECTOR))
      // Images update their aspect ratio on load; a stable placeholder is not
      // their final geometry. Failed images are complete and do not block.
      if (pendingMedia || pendingBlock) {
        previousLayout = ''
        stableFrames = 0
        stableSince = now
        return false
      }
      // 虚拟列表总高是估算值；相邻行一增一减、宽度重排、滚动补偿都可能
      // 不改变 scrollHeight。检查已挂载行的实际尺寸/位置以及视口，直到
      // ResizeObserver → virtualizer → React 的纠正连续多帧安静下来。
      // 只比较整像素、且不受 transform 影响的几何：进场动画（如 chat-motion-pane-in）会逐帧
      // 平移 rect.top，并让行高在 88.37/88.38 这类亚像素值间抖动；计入签名的话，动画播完前
      // 永远判不稳定。
      const bounds = viewportEl.getBoundingClientRect()
      const layout = JSON.stringify([
        Math.round(viewportEl.scrollTop), viewportEl.scrollHeight, viewportEl.clientWidth, viewportEl.clientHeight,
        contentEl.scrollHeight, contentEl.clientWidth,
        ...[...contentEl.querySelectorAll<HTMLElement>('[data-chat-reading-row]')].map(row => {
          const rect = row.getBoundingClientRect()
          return [
            row.dataset.messageId ?? row.dataset.chatRowIndex,
            Math.round(rect.top - bounds.top), Math.round(rect.width), Math.round(rect.height),
          ]
        }),
      ])
      if (layout === previousLayout) stableFrames += 1
      else {
        previousLayout = layout
        stableFrames = 0
        stableSince = now
      }
      if (stableFrames < 2 || now - stableSince < OPEN_SETTLE_QUIET_MS) return false

      completeNow()
      return true
    }
    const scheduleReadyCheck = () => {
      if (cancelled || readyRaf !== null || committedRenderRequestRef.current === renderRequestId) return
      readyRaf = requestAnimationFrame(() => {
        readyRaf = null
        if (completeIfReady() === false) scheduleReadyCheck()
      })
    }

    const observer = new MutationObserver(() => {
      // 内容在两个采样之间换过，即使占位高度相同也重新等待布局交接。
      stableFrames = 0
      stableSince = performance.now()
      scheduleReadyCheck()
    })
    observer.observe(contentEl, {
      attributes: true,
      attributeFilter: ['data-chat-heavy-hydrated', 'data-chat-async-pending'],
      childList: true,
      subtree: true,
    })
    // rAF 暂停时也能结束等待；媒体加载和虚拟列表测高在揭开后继续。
    timeoutId = window.setTimeout(completeNow, Math.max(0, deadline - performance.now()))
    scheduleReadyCheck()
    return () => {
      cancelled = true
      observer.disconnect()
      if (readyRaf !== null) cancelAnimationFrame(readyRaf)
      if (timeoutId !== null) window.clearTimeout(timeoutId)
    }
  }, [contentEl, viewportEl, conversationId, onInitialRender, renderRequestId])


  useLayoutEffect(() => {
    if (!contentEl) return
    const finish = measureChatSurface(
      'conversation-visible',
      contentEl,
      conversationId ?? 'empty',
    )
    return finish
  }, [conversationId, contentEl])

  const prevMessagesRef = useRef({ conversationId, count: messages.length, lastId: messages[messages.length - 1]?.id })
  const [navOverlayStore] = useState(createNavigatorOverlayStore)
  const listRootRef = useRef<HTMLDivElement | null>(null)
  const navigatorNodesRef = useRef<MessageNavigatorNode[]>([])
  const navigatorSettleRafRef = useRef<number | null>(null)
  const navigatorSettleGenerationRef = useRef(0)
  // endNavigatorSession 的解锁 rAF 链；clear 时必须 cancel，避免卸载后 setState。
  const navigatorUnlockRafRef = useRef<number | null>(null)
  const navigatorUnlockGenerationRef = useRef(0)
  const headingNavigationTargetRef = useRef<{ anchorId: string; sourceId: string; targetIndex: number } | null>(null)

  // 导航「先渲染再跳」：在当前视口不动的前提下，把目标行附近强制挂进 DOM 测高。
  const [forceMountRenderIndex, setForceMountRenderIndex] = useState<number | null>(null)
  const forceMountRenderIndexRef = useRef<number | null>(null)
  forceMountRenderIndexRef.current = forceMountRenderIndex
  // 导航全程锁：禁止 virtualizer 因测高改 scrollTop（那是上下抽的主因）。
  const navigationLockRef = useRef(false)
  const disclosureAnchorRef = useRef<{ key: string | number | bigint; button: HTMLElement } | null>(null)
  // 准备阶段冻结的阅读位置；hold 跳转前绝不能被动挪走。
  const navigatorFrozenScrollTopRef = useRef<number | null>(null)
  // 跳转后 paint 前钉住。jumped=false 时只在 layout 里跳一次，避免 rAF 跳完再被测高扯。
  const navigatorHoldRef = useRef<{
    generation: number
    targetIndex: number | null
    rowOffset: number | null
    readingBlock?: ChatReadingBlock
    focusMessageId?: string
    frames: number
    stable: number
    jumped: boolean
    lastHeight: number
    lastTotalSize: number
  } | null>(null)
  // 「回到底部」落地 hold：代码块/重内容在底部挂载后撑高，需连续钉底到稳定。
  const bottomHoldRef = useRef<{
    generation: number
    frames: number
    stable: number
    lastScrollHeight: number
  } | null>(null)
  const [navigatorHoldEpoch, setNavigatorHoldEpoch] = useState(0)
  const [reasoningReveal, setReasoningReveal] = useState<{ messageId: string; generation: number } | null>(null)
  const [bottomHoldEpoch, setBottomHoldEpoch] = useState(0)
  // Recalculate reserve after hydrated content changes height during bottomHold.
  const [reserveEpoch, setReserveEpoch] = useState(0)
  const [navigatorLockActive, setNavigatorLockActive] = useState(false)



  // 消息区内置右键菜单（原生菜单被全局屏蔽，见 main.tsx）。
  const [msgMenu, setMsgMenu] = useState<
    { anchor: MessageMenuAnchor; selectionText: string; messageText: string | null } | null
  >(null)

  // 底部跟随：外置 live 时 document-flow 高度变化 → RO contentGrowth 钉底。
  // RO 未投递时由流式行在每次提交后调 notifyContentGrowth 补一枪（jsdom）。
  const { handle: followHandle, following, showJumpButton } = useScrollFollow({
    viewport: viewportEl,
    content: contentEl,
    trackKeys: true,
    // 出字中逐行增长缓动到底；打开会话、导航与回到底部仍瞬时。
    glideGrowth: streaming && !streamFrozen,
    glideMaxLagPx: STATUS_LINE_MAX_LAG_PX,
  })
  // 回到底部按钮：消失时收缩淡出再卸载。
  const jumpButton = usePresence(showJumpButton)
  const followContext = useMemo(() => ({
    following,
    isFollowing: followHandle.isFollowing,
    notifyContentGrowth: followHandle.notifyContentGrowth,
  }), [following, followHandle])
  const { contentWidth, widthReady, anchorRef: widthAnchorRef, prepareWidthChange, restoreAnchor: restoreWidthAnchor } = useChatWidthLayout(
    contentEl, viewportEl, followHandle, navigationLockRef,
  )

  // Preserve the reader's follow intent while the row changes positioning at settle.
  const streamFollowIntentRef = useRef(true)
  if (streaming || streamFrozen) {
    streamFollowIntentRef.current = following
  }



  const legacyPlanMessageId = useMemo(() => {
    const legacyPlan = agentPlanState?.plan?.trim()
    if (!hasAgentPlanText(legacyPlan)) return null
    const hasMessagePlan = historyMessages.some((message) => Boolean(
      hasAgentPlanText((message.agent_plan ?? message.agentPlan)?.plan),
    ))
    if (hasMessagePlan) return null
    return [...historyMessages]
      .reverse()
      .find((message) => message.role === 'assistant' && message.content.trim() === legacyPlan)
      ?.id ?? null
  }, [agentPlanState, historyMessages])

  const messageIndexById = baseProjection.messageIndexById

  // 最后一轮回答的成员与已占用模型，整轮算一次：逐行调 isLastAssistantTurn /
  // occupiedReplyModels 是每行一次全量扫描，而且每次返回新数组，会让该行的 memo 失效。
  const tail = useMemo(() => beforeGap ? messages.filter(message => !beforeGap.has(message.id)) : messages,
    [beforeGap, messages])
  const lastAssistantTurn = useMemo(() => {
    const last = tail[tail.length - 1]
    // 最后一条是回答时，它所在的这一轮就是最后一轮。
    const span = last ? assistantTurnSpan(tail, last.id) : null
    if (!last || !span) return null
    return {
      ids: new Set(span.siblings.map(message => message.id)),
      occupiedModels: occupiedReplyModels(tail, last.id, sessionProviderId, sessionModel),
    }
  }, [tail, sessionModel, sessionProviderId])

  const boundaries = useMemo(() => {
    const resolved = resolveCompactionBoundaries(messages, contextState)
    if (!paged || !resolved.length) return resolved
    // A split point can be on screen while the actual divider is in an
    // unloaded interval. Only use a fallback confirmed by the stored directory.
    const anchors = new Map(historyDirectory.filter(entry => entry.kind === 'compaction')
      .map(entry => [entry.id, entry.message_id]))
    return resolved.filter(({ record, afterIndex }) => {
      const anchor = anchors.get(`compaction-${record.id}`) ?? record.display_after_message_id
        ?? record.displayAfterMessageId ?? record.source_until_message_id ?? record.sourceUntilMessageId
      return messages[afterIndex]?.id === anchor
    })
  }, [contextState, historyDirectory, paged, messages])

  const clearBoundaries = useMemo(
    () => resolveClearBoundaries(messages, contextState),
    [contextState, messages],
  )

  const boundariesByAfterIndex = useMemo(() => {
    const map = new Map<number, CompactionBoundaryView[]>()
    for (const boundary of boundaries) {
      const existing = map.get(boundary.afterIndex) ?? []
      existing.push(boundary)
      map.set(boundary.afterIndex, existing)
    }
    return map
  }, [boundaries])

  const clearBoundariesByAfterIndex = useMemo(() => {
    const map = new Map<number, ContextClearBoundaryView[]>()
    for (const boundary of clearBoundaries) {
      const existing = map.get(boundary.afterIndex) ?? []
      existing.push(boundary)
      map.set(boundary.afterIndex, existing)
    }
    return map
  }, [clearBoundaries])

  const isSettledStandardHistory =
    historyMessages === messages
    && !beforeGap
    && !forkOrigin
    && !agentHandoffs?.length
    && boundaries.length === 0
    && clearBoundaries.length === 0
    && !liveGroupModels
    && !animateClearBoundaryId
    && !hasLiveAliases

  const settledTimeline = useMemo<CachedSettledTimelineProjection | null>(() => {
    if (!isSettledStandardHistory) return null
    if (baseProjection.settledTimeline) return baseProjection.settledTimeline
    const foldedList = foldMessageGroups(messages)
    const list: HistoryRenderItem[] = [
      { kind: 'spacer', key: 'padding-top', size: LIST_EDGE_PADDING_PX },
    ]
    const sentModelsByGroup = collectSentModelsByGroup(foldedList)
    let hasGroupItems = false
    for (const item of foldedList) {
      if (item.type === 'group') {
        hasGroupItems = true
        list.push({
          kind: 'group',
          key: `group-${item.groupId}`,
          groupId: item.groupId,
          messages: item.messages,
        })
        for (const message of item.messages) appendInterruptionItem(list, message)
      } else {
        const message = item.message
        const groupId = message.role === 'user' ? (message.group_id ?? message.groupId ?? null) : null
        const sentModels = groupId ? sentModelsByGroup.get(groupId) : undefined
        const index = messageIndexById.get(message.id)
        const previous = index != null ? messages[index - 1] : undefined
        const estimatedWorkDurationMs = computeEstimatedWorkDurationMs(message, previous)
        list.push({ kind: 'message', key: message.id, message, sentModels, estimatedWorkDurationMs })
        appendInterruptionItem(list, message)
      }
    }
    const renderIndex = new Map<string, number>()
    const outlineIndexByOwner = new Map<string, number>()
    const revisionParts = new Array<string>(list.length)
    for (let i = 0; i < list.length; i++) {
      const item = list[i]
      renderIndex.set(item.key, i)
      revisionParts[i] = measurementKey(item)
      if (item.kind === 'message' && item.message.role === 'assistant') {
        outlineIndexByOwner.set(item.message.id, i)
      } else if (item.kind === 'group') {
        for (const message of item.messages) outlineIndexByOwner.set(message.id, i)
      }
    }
    const cachedTimeline: CachedSettledTimelineProjection = {
      folded: foldedList,
      historyItems: list,
      hasGroupItems,
      measurementKeys: revisionParts,
      measurementRevision: revisionParts.join('|'),
      renderIndexByKey: renderIndex,
      outlineRenderIndexByOwner: outlineIndexByOwner,
      loadedNavigatorNodes: buildMessageNavigatorNodes({
        folded: foldedList,
        boundaries: [],
        clearBoundaries: [],
        renderIndexByKey: renderIndex,
      }),
    }
    baseProjection.settledTimeline = cachedTimeline
    return cachedTimeline
  }, [baseProjection, isSettledStandardHistory, messageIndexById, messages])

  const folded = useMemo(
    () => settledTimeline?.folded ?? foldMessageGroups(historyMessages),
    [historyMessages, settledTimeline],
  )

  const appendCompactionItems = useCallback((
    list: HistoryRenderItem[],
    afterIndex: number,
  ) => {
    const boundaries = boundariesByAfterIndex.get(afterIndex)
    if (!boundaries) return
    for (const boundary of boundaries) {
      const recordId = boundary.record.id
      list.push({
        kind: 'compaction-divider',
        key: `compaction-divider-${recordId}`,
        boundary,
      })
      list.push({
        kind: 'compaction-summary',
        key: `compaction-summary-${recordId}`,
        boundary,
      })
    }
  }, [boundariesByAfterIndex])

  const appendCompactionSlot = useCallback((
    list: HistoryRenderItem[],
    afterIndex: number,
  ) => {
    appendCompactionItems(list, afterIndex)
    const clears = clearBoundariesByAfterIndex.get(afterIndex)
    if (!clears) return
    for (const boundary of clears) {
      const recordId = boundary.record.id
      list.push({
        kind: 'context-clear-divider',
        key: `context-clear-divider-${recordId}`,
        boundary,
        animate: animateClearBoundaryId === recordId,
      })
    }
  }, [
    appendCompactionItems,
    animateClearBoundaryId,
    clearBoundariesByAfterIndex,
  ])

  // The row claims its stable key before the first token. Content is not part of
  // this item: MessageRowBubble reads it from the stream store, so a token frame
  // re-renders that one row and nothing in the list.
  const liveItem = useMemo<LiveRenderItem | null>(() => {
    if (!liveRowKey) return null
    if (liveGroup) {
      return { kind: 'live-group', key: liveRowKey, groupId: liveGroup.groupId }
    }
    return {
      kind: 'streaming',
      key: liveRowKey,
      // Prefer real message id when known so context-menu / navigator can target it;
      // the virtualizer row key is still liveRowKey (not this id).
      messageId: liveMessageId || 'streaming-assistant',
      live: {
        messageStreaming: streaming && !streamFrozen,
        // 冻结帧（settle 等 twin 落地 / 本地取消等 invoke 返回）里 Markdown 上下文保持
        // 「出字中」：mermaid 继续显示源码、岛保持 eager，把源码→出图这类内容变化留给
        // twin 首挂一次完成，而不是 live 行先变一次、twin 再变一次。出错后长期停留的冻结
        // 预览没有 twin 来接手，才切回落库态，让 mermaid 出图、控件可用。
        markdownStreaming: streaming || !error,
        reasoningLive: !streamFrozen,
      },
    }
  }, [error, liveGroup, liveMessageId, liveRowKey, streamFrozen, streaming])
  // 历史项只在消息/压缩边界/组模型身份变化时重建。高频流式文本不进入依赖；
  // live 行单独挂在 virtualizer 外的文档流尾部。
  const { historyItems, gapIndex } = useMemo(() => {
    if (settledTimeline) {
      return { historyItems: settledTimeline.historyItems, gapIndex: null }
    }
    const list: HistoryRenderItem[] = [
      { kind: 'spacer', key: 'padding-top', size: LIST_EDGE_PADDING_PX },
    ]

    const sourceId = forkOrigin?.conversation_id ?? forkOrigin?.conversationId
    const forkRow = sourceId && forkOrigin
      ? { kind: 'fork-origin' as const, key: `fork-${sourceId}`, sourceId, title: forkOrigin.title }
      : null
    const forkAnchor = forkOrigin?.display_after_message_id ?? forkOrigin?.message_id ?? forkOrigin?.messageId
    // Old forks may exclude their source anchor. Only fall back to the top when
    // the complete history is loaded and the anchor really is absent.
    if (forkRow && !paged && (!forkAnchor || !messageIndexById.has(forkAnchor))) list.push(forkRow)

    const handoffsByAnchor = new Map(agentHandoffs?.map(handoff => [handoff.after_message_id, handoff]))
    // A CLI slash command can append messages without dispatching the waiting handoff.
    const awaitingDispatch = externalHistory?.method === 'ProviderHandoff' && externalHistory.delivery.state === 'Ready'
      ? externalHistory.through_message_id : null
    const appendBoundaries = (index: number) => {
      appendCompactionSlot(list, index)
      const anchor = messages[index].id
      const handoff = handoffsByAnchor.get(anchor)
      if (handoff) list.push({
        kind: 'agent-handoff', key: `handoff-${anchor}`, handoff, pending: anchor === awaitingDispatch || index === messages.length - 1,
      })
    }

    // 多模型一问多答（任务 06-30）：把同一 group_id 的连续 assistant 消息折成一个 group item，
    // 横向并排多列；其余消息线性 push（折叠逻辑是纯函数 foldMessageGroups，便于单测）。
    // R8：先收集 group_id → 本次所发模型列表，给该组对应 user 消息加模型标签行。
    const sentModelsByGroup = collectSentModelsByGroup(folded)
    // 流式态下本组 assistant 尚未落库 → 从实时列补出模型列表，让 user 消息标签即时出现。
    if (
      liveGroupModels
      && liveGroupModels.labels.length > 0
      && !sentModelsByGroup.has(liveGroupModels.groupId)
    ) {
      sentModelsByGroup.set(
        liveGroupModels.groupId,
        liveGroupModels.labels,
      )
    }

    // The gap is a paging boundary between real rows and has no visual height.
    let gapIndex: number | null = null
    for (const item of folded) {
      if (beforeGap && gapIndex === null && !beforeGap.has(item.type === 'group' ? item.messages[0].id : item.message.id)) {
        gapIndex = list.length
      }
      if (item.type === 'group') {
        list.push({
          kind: 'group',
          key: liveRowModel.resolveGroupKey(item.groupId),
          groupId: item.groupId,
          messages: item.messages,
        })
        const boundaryIndices = new Set<number>()
        for (const message of item.messages) {
          appendInterruptionItem(list, message)
          if (forkRow && message.id === forkAnchor) list.push(forkRow)
          const index = messageIndexById.get(message.id)
          if (index != null) boundaryIndices.add(index)
        }
        for (const index of boundaryIndices) {
          appendBoundaries(index)
        }
      } else {
        const message = item.message
        const groupId = message.role === 'user' ? (message.group_id ?? message.groupId ?? null) : null
        const sentModels = groupId ? sentModelsByGroup.get(groupId) : undefined
        const index = messageIndexById.get(message.id)
        const previous = index != null ? messages[index - 1] : undefined
        const estimatedWorkDurationMs = computeEstimatedWorkDurationMs(message, previous, beforeGap)
        list.push({ kind: 'message', key: liveRowModel.resolveMessageKey(message.id), message, sentModels, estimatedWorkDurationMs })
        appendInterruptionItem(list, message)
        if (forkRow && message.id === forkAnchor) list.push(forkRow)
        if (index != null) appendBoundaries(index)
      }
    }

    return { historyItems: list, gapIndex: beforeGap ? gapIndex ?? list.length : null }
  // liveRowKey / origins intentionally omitted: settle aliases are applied when
  // historyMessages/folded change (the twin re-enters history). Token frames must
  // not rebuild committed rows.
  }, [agentHandoffs, appendCompactionSlot, beforeGap, externalHistory, folded, forkOrigin, messages, paged, liveGroupModels, liveRowModel, messageIndexById, settledTimeline])

  const errorItem = useMemo<RenderItem | null>(() => {
    const last = tail.at(-1)
    let index = tail.length - 1
    let degraded: DegradedAnswer | undefined
    let hasExternalError = false
    let hasOtherReply = false
    // 只检查当前轮。按原问题重试会替换此后的回复，所以要保留同轮其他有效回答。
    for (; index >= 0 && tail[index].role === 'assistant'; index--) {
      const message = tail[index]
      if (message.degraded && message.degraded.kind !== 'collaboration_incomplete') {
        degraded ??= message.degraded
      } else if ((message.stream_outcome ?? message.streamOutcome) === 'error'
        && !message.id.startsWith('subagent-result-') && !(message.irc_message ?? message.ircMessage)) {
        hasExternalError = true
      } else if ((message.stream_outcome ?? message.streamOutcome) !== 'error'
        && !message.id.startsWith('subagent-result-') && !(message.irc_message ?? message.ircMessage)) {
        hasOtherReply = true
      }
    }
    if (error) {
      const saved = last?.role === 'assistant' && (last.stream_outcome ?? last.streamOutcome) === 'error' ? last.degraded : null
      degraded = saved && (saved.detail === error || saved.reason === error)
        ? saved
        : streamErrorDegraded(error, i18n[lang])
    }
    const retryMessageId = hasOtherReply ? null : tail[index]?.role === 'user' ? tail[index].id : null
    if (!degraded) {
      if (!hasExternalError || !retryMessageId || !onRegenerateMessage || streaming || streamFrozen) {
        return null
      }
      return { kind: 'error', key: 'error', retryMessageId }
    }
    return { kind: 'error', key: 'error', degraded, retryMessageId }
  }, [error, lang, onRegenerateMessage, streamFrozen, streaming, tail])

  const [multiAnswerViewMode] = useMultiAnswerViewMode()
  const hasHistoryGroup = useMemo(
    () => settledTimeline?.hasGroupItems ?? historyItems.some((item) => item.kind === 'group'),
    [historyItems, settledTimeline],
  )
  const hasWideGroups = multiAnswerViewMode === 'columns' && (Boolean(liveGroup) || hasHistoryGroup)
  const layoutKey = `${conversationId ?? 'empty'}:${contentWidth}:${multiAnswerViewMode}`
  const rememberedReadingPosition = useMemo(
    () => conversationId ? recallChatReadingPosition(conversationId) : null,
    [conversationId],
  )
  const animateLiveEntrance = !liveItem || rememberedReadingPosition?.following !== false
    || rememberedReadingPosition.rowKey !== readingRowKey(liveItem)
  const { liveRowRef, getLiveRowSize, measureRow } = useLiveRowMeasurement(layoutKey, liveRowKey)
  const measurementRevision = useMemo(
    () => settledTimeline?.measurementRevision ?? historyItems.map(measurementKey).join('|'),
    [historyItems, settledTimeline],
  )

  // Persistent measurements apply only to history. The live handoff has one
  // temporary estimate, consumed by measureRow when the committed row mounts.
  const viewportHeight = viewportEl?.clientHeight || 800
  const { estimatedSizeByKey, totalEstimatedHeight, getItemKey } = useMemo(() => {
    const map = new Map<string, number>()
    let totalHeight = 0
    const precomputedKeys = settledTimeline?.measurementKeys
    const estimateWidth = Math.min(contentWidth, 848)
    for (let i = 0; i < historyItems.length; i++) {
      const item = historyItems[i]
      if (item.kind === 'spacer') {
        map.set(item.key, item.size)
        totalHeight += item.size
        continue
      }
      const rowKey = precomputedKeys?.[i] ?? measurementKey(item)
      const cached = getCachedRowMeasurement(layoutKey, rowKey)
      if (cached !== undefined) {
        map.set(item.key, cached)
        totalHeight += cached
        continue
      }
      let messages = item.kind === 'message' && !item.message.delegation_task_id
        ? [item.message]
        : item.kind === 'group' ? item.messages : []
      if (item.kind === 'group' && multiAnswerViewMode === 'tabs') {
        const active = messages.find(message => message.id === groupSelections?.[item.groupId]) ?? messages[0]
        messages = active ? [active] : []
      }
      let cost = 0
      let height = 0
      // Ordinary replies keep their reading width even when a group widens the list.
      for (const message of messages) {
        const metrics = estimateSingleMessageMetrics(message, estimateWidth)
        cost += metrics.cost
        height = Math.max(height, metrics.height)
      }
      // Columns scroll independently inside one height-limited row. A tabbed
      // group lays out only its active answer. Both also render a model picker.
      if (item.kind === 'group') {
        if (multiAnswerViewMode === 'columns') height = Math.min(height, viewportHeight)
        height += 48
      }
      const base = item.kind === 'group' ? 180 : 88
      // Mount cost decides the virtualized window; row size must be estimated in
      // rendered pixels so a long answer does not begin hundreds of pixels short.
      const estimated = Math.max(base, height + (cost > 800 ? 24 : 0))
      map.set(item.key, estimated)
      totalHeight += estimated
    }
    // TanStack rebuilds positions when this callback changes. Refresh it with
    // the row data and geometry estimates, not on every scroll render.
    return {
      estimatedSizeByKey: map,
      totalEstimatedHeight: totalHeight,
      getItemKey: (index: number) => layoutScopedVirtualKey(layoutKey, historyItems[index]?.key ?? `row-${index}`),
    }
  }, [contentWidth, groupSelections, historyItems, layoutKey, multiAnswerViewMode, settledTimeline, viewportHeight])

  // Live is not a virtualizer row — chrome tail below carries live +
  // status/error/send-reserve, so token growth never remeasures a combined tail.
  const itemCount = historyItems.length
  // 列表跨会话复用（不按会话 key 重建）。切换的渲染里先保存已提交会话的阅读位置和测量，
  // 再把 virtualizer 换成目标会话的行尺寸。两件事都必须在 useVirtualizer → setOptions 之前：
  // setOptions 会立刻按新行计算位置（贴底时的 end 锚点路径）。
  // 保存每个已提交会话只做一次：被中断/丢弃的渲染（startTransition、StrictMode）已经改过
  // virtualizer，之后再存会把别的会话的行记到已提交会话名下。
  const saveMeasurementSnapshotRef = useRef<() => void>(() => {})
  const committedConversationRef = useRef(conversationId)
  const committedSavedRef = useRef(false)
  const virtualizerConversationRef = useRef(conversationId)
  const virtualizerRef = useRef<Virtualizer<HTMLDivElement, HTMLDivElement> | null>(null)
  if (conversationId !== committedConversationRef.current && !committedSavedRef.current) {
    committedSavedRef.current = true
    saveMeasurementSnapshotRef.current()
  }
  const historyItemsRef = useRef<HistoryRenderItem[]>(historyItems)
  historyItemsRef.current = historyItems
  const itemAt = useCallback((index: number) => historyItemsRef.current[index], [])
  const estimateSizeRef = useRef(estimatedSizeByKey)
  estimateSizeRef.current = estimatedSizeByKey
  const observeRect: ReactVirtualizerOptions<HTMLDivElement, HTMLDivElement>['observeElementRect'] = useCallback((instance, callback) => {
    if (import.meta.env.MODE === 'test') {
      callback({ width: 1024, height: viewportEl?.clientHeight || 800 })
      return undefined
    }
    return observeVirtualRect(instance, callback)
  }, [viewportEl])
  const syncVirtualOffsetRef = useRef<((offset: number) => void) | null>(null)
  const observeOffset: ReactVirtualizerOptions<HTMLDivElement, HTMLDivElement>['observeElementOffset'] = useCallback((instance, callback) => {
    syncVirtualOffsetRef.current = offset => callback(offset, false)
    const cleanup = observeVirtualOffset(instance, callback)
    return () => {
      syncVirtualOffsetRef.current = null
      cleanup?.()
    }
  }, [])
  const initialMeasurementsCache = useMemo(
    () => restoreMeasurementSnapshot(conversationId, layoutKey, measurementRevision),
    [conversationId, layoutKey, measurementRevision],
  )
  // Start the first virtual range at the reading position. Mounting the top
  // of a long history just to unmount it when the viewport attaches parses
  // and measures messages the reader never sees.
  const openingOffset = () => {
    if (focusMessageId) return 0
    if (rememberedReadingPosition && !rememberedReadingPosition.following) return rememberedReadingPosition.scrollTop
    return Math.max(0, totalEstimatedHeight - viewportHeight)
  }
  const switchingVirtualizer = virtualizerRef.current
  if (switchingVirtualizer && virtualizerConversationRef.current !== conversationId) {
    virtualizerConversationRef.current = conversationId
    // measure() 清空尺寸缓存、pendingMin 并递增版本号，保证随后的 getMeasurements 真正重算；
    // 渲染期不能 notify，临时屏蔽 onChange（同 measureHistoryRow）。
    const onChange = switchingVirtualizer.options.onChange
    switchingVirtualizer.options.onChange = () => {}
    try {
      switchingVirtualizer.measure()
    } finally {
      switchingVirtualizer.options.onChange = onChange
    }
    for (const item of initialMeasurementsCache) switchingVirtualizer.itemSizeCache.set(item.key, item.size)
    switchingVirtualizer.scrollOffset = openingOffset()
  }
  const widthAnchorIndex = widthAnchorRef.current?.index ?? null
  const htmlRowRetention = useMemo(() => ({ layoutKey, lastSeen: new WeakMap<Element, number>() }), [layoutKey])
  const renderIndexByKey = useMemo(
    () => settledTimeline?.renderIndexByKey ?? new Map(historyItems.map((item, index) => [item.key, index])),
    [historyItems, settledTimeline],
  )
  const virtualizer = useVirtualizer<HTMLDivElement, HTMLDivElement>({
    count: itemCount,
    enabled: true,
    getScrollElement: () => scrollRef.current,
    // All scroll writes go through the same follow controller.
    scrollToFn: (offset, options) => followHandle.scrollToOffset(offset, options),
    observeElementRect: observeRect,
    observeElementOffset: observeOffset,
    estimateSize: (index) => {
      const item = itemAt(index)
      if (!item) return 96
      return getLiveRowSize(item.key) ?? estimateSizeRef.current.get(item.key) ?? 96
    },
    // Include the measured content width in TanStack's key space. A stable
    // message key must remain stable within one layout, but a width change is
    // a different geometry universe: old internal itemSizeCache entries must
    // not be reused for rows that have not been mounted again yet.
    getItemKey,
    initialMeasurementsCache,
    measureElement: (element, entry, instance) => {
      if (entry) prepareWidthChange(entry.borderBoxSize?.[0]?.inlineSize ?? element.offsetWidth)
      // TanStack's default sync path returns itemSizeCache when present. For
      // absolutely positioned chat rows that can leave the next row 10s of px
      // too early, so a mount must synchronously replace cache with real DOM size.
      const measured = measureChatVirtualRow(
        element,
        entry,
        instance.options.horizontal,
      )
      const key = element.dataset.chatItemKey
      if (key) {
        let size = Math.max(1, measured)
        const index = Number(element.dataset.index)
        const virtualKey = Number.isInteger(index) ? instance.options.getItemKey(index) : key
        const rowItem = Number.isInteger(index) ? itemAt(index) : undefined
        const logicalKey = rowItem?.key
        const previousSize = instance.itemSizeCache.get(virtualKey)
        // No ResizeObserver entry: tables, code, and a reused row can already
        // be taller than the cache, and nothing else will deliver an entry if
        // the box does not change again. A 0 offset is not laid out — keep
        // the cache so the caller cannot shrink the row onto the next one.
        if (!entry && previousSize !== undefined && Number.isInteger(index)) {
          size = unobservedChatRowSize(element, previousSize, instance.options.horizontal) ?? previousSize
        }
        if (previousSize === undefined || Math.abs(previousSize - size) > 0.5) {
          // Remeasure compensation. External live never hits this for token growth.
          followHandle.markLayoutCompensation()
        }
        // 行内还有未 hydrate 的 heavy island（Mermaid/HTML 预览等 fallback 与真身
        // 几何不同）时，只让 TanStack 内部照常测量，不写持久 measurement cache：
        // fallback 高度一旦入缓存，下次打开该会话会先按错误高度布局、hydrate 后再跳。
        if (!element.querySelector(NAVIGATOR_PENDING_SELECTOR)) {
          if (logicalKey) estimateSizeRef.current.set(logicalKey, size)
          setCachedRowMeasurement(layoutKey, key, size)
        }
        // ResizeObserver runs before paint. Commit measurements and sibling
        // positions synchronously to the DOM while letting React batch any
        // range updates across all entries in the same observer delivery.
        // Ref measurements have no entry and must never flush inside React.
        if (Number.isInteger(index) && previousSize !== size) {
          if (entry) {
            instance.resizeItem(index, size)
            syncVirtualizerDomPositions(instance, historySizerRef.current, tailWrapRef.current)
          } else if (previousSize !== undefined) {
            instance.resizeItem(index, size)
          }
        }
        return size
      }
      return measured
    },
    rangeExtractor: useCallback((range: Range) => {
      // A fixed row count can mount tens of screens of long answers. Keep up
      // to two viewports on each side, still capped at six rows for short chat.
      const budget = viewportHeight * 2
      const rowHeight = (index: number) => {
        const item = historyItems[index]
        return item ? estimateSizeRef.current.get(item.key) ?? 96 : 96
      }
      let from = range.startIndex
      let to = range.endIndex
      let height = 0
      while (from > 0 && range.startIndex - from < range.overscan && height < budget) {
        const nextHeight = height + rowHeight(from - 1)
        // Keep the immediate scroll neighbor, but don't mount a whole large
        // reply beyond it just because the preceding short rows fit.
        if (from !== range.startIndex && nextHeight > budget) break
        height = nextHeight
        from--
      }
      height = 0
      while (to < range.count - 1 && to - range.endIndex < range.overscan && height < budget) {
        const nextHeight = height + rowHeight(to + 1)
        if (to !== range.endIndex && nextHeight > budget) break
        height = nextHeight
        to++
      }
      const indexes = Array.from({ length: to - from + 1 }, (_, index) => from + index)
      const retained = retainedHtmlIndexes(contentEl, htmlRowRetention, renderIndexByKey, range)
      if (!retained.length && forceMountRenderIndex == null && widthAnchorIndex == null) return indexes
      const set = new Set(indexes)
      for (const index of retained) set.add(index)
      // 消息导航：目标行附近强制挂载渲染测高，再一次性跳转。
      for (const forced of [forceMountRenderIndex, widthAnchorIndex]) {
        if (forced == null || itemCount === 0) continue
        const from = Math.max(0, forced - NAVIGATOR_FORCE_MOUNT_RADIUS)
        const to = Math.min(itemCount - 1, forced + NAVIGATOR_FORCE_MOUNT_RADIUS)
        for (let index = from; index <= to; index += 1) set.add(index)
      }
      return [...set].sort((a, b) => a - b)
    }, [contentEl, forceMountRenderIndex, historyItems, htmlRowRetention, itemCount, renderIndexByKey, viewportHeight, widthAnchorIndex]),


    overscan: 6,
    // jsdom/test environments have no layout box before the first observer tick;
    // a conservative initial viewport keeps the first render useful while the
    // real browser immediately replaces it with the measured client rect.
    initialRect: { width: 0, height: viewportHeight },
    initialOffset: openingOffset,
    // TanStack's end anchoring bypasses shouldAdjustScrollPositionOnItemSizeChange.
    // Disable it when the reader takes over, including disclosure clicks at bottom.
    anchorTo: following ? 'end' : 'start',
    scrollEndThreshold: 12,
    followOnAppend: false,
    useAnimationFrameWithResizeObserver: false,
    // Commit the new visible range before a fast scroll can paint an empty frame.
    useFlushSync: true,
  })
  virtualizerRef.current = virtualizer
  virtualizer.shouldAdjustScrollPositionOnItemSizeChange = (item, _delta, instance) => {
    // 导航 prepare/hold 期间禁止测高改 scrollTop：那是点导航后上下抽的主因。
    if (navigationLockRef.current || widthAnchorRef.current) return false
    const anchor = disclosureAnchorRef.current
    if (anchor?.key === item.key && anchor.button.isConnected && viewportEl) {
      const button = anchor.button.getBoundingClientRect()
      const viewport = viewportEl.getBoundingClientRect()
      // The clicked heading stays in place while details below it resize,
      // even when the containing virtual row starts above the viewport.
      if (button.bottom > viewport.top && button.top < viewport.bottom) return false
    }
    return shouldAdjustChatItemSizeChange(item, {
      scrollOffset: instance.scrollOffset ?? 0,
      scrollAdjustments: instance.scrollAdjustments,
      itemSizeCache: instance.itemSizeCache,
    })
  }

  const virtualItems = virtualizer.getVirtualItems()
  const historySize = virtualizer.getTotalSize()
  const measureHistoryRow = useCallback((element: HTMLDivElement | null) => {
    // Ref attachment is already inside React's commit. Its measurements must
    // schedule the follow-up render without recursively calling flushSync.
    // Scroll events and ResizeObserver deliveries keep synchronous updates.
    const onChange = virtualizer.options.onChange
    virtualizer.options.onChange = (instance) => onChange(instance, false)
    try {
      measureRow(element, virtualizer)
    } finally {
      virtualizer.options.onChange = onChange
    }
  }, [measureRow, virtualizer])
  const correctMountedRows = useCallback((rows: readonly HTMLDivElement[]): boolean => {
    const instance = virtualizerRef.current
    if (!instance || rows.length === 0) return false
    const onChange = instance.options.onChange
    instance.options.onChange = (next) => onChange(next, false)
    let changed = false
    try {
      for (const row of rows) changed = correctCachedChatRow(row, instance) || changed
    } finally {
      instance.options.onChange = onChange
    }
    return changed
  }, [])
  const mountedVirtualRows = useCallback((): HTMLDivElement[] => {
    const wrap = tailWrapRef.current
    if (!wrap) return []
    const rows: HTMLDivElement[] = []
    for (let i = 0; i < wrap.children.length; i++) {
      const child = wrap.children[i]
      if (child instanceof HTMLDivElement && child.dataset.index !== undefined) {
        rows.push(child)
      }
    }
    return rows
  }, [])
  // Same as LegendList (T3code's list): re-read every mounted row after each
  // commit, so a stale cache is fixed before paint instead of waiting for an
  // observer delivery that may never come. Unchanged rows are a no-op.
  // A correction re-renders before paint; a row whose height depends on layout
  // never converges and React aborts after 50 nested updates (#185). Cap the
  // chain per frame; ResizeObserver still delivers the final box after layout.
  const commitCorrectionRef = useRef({ passes: 0, frame: 0 })
  useLayoutEffect(() => {
    syncVirtualizerDomPositions(virtualizer, historySizerRef.current, tailWrapRef.current)
    const chain = commitCorrectionRef.current
    if (chain.passes >= MAX_COMMIT_ROW_CORRECTIONS) return
    if (!correctMountedRows(mountedVirtualRows())) {
      chain.passes = 0
      return
    }
    chain.passes += 1
    if (!chain.frame) chain.frame = requestAnimationFrame(() => { chain.passes = 0; chain.frame = 0 })
  })
  useEffect(() => () => cancelAnimationFrame(commitCorrectionRef.current.frame), [])
  // Conversation switches no longer remount the list, and a width bucket change
  // reuses the same nodes. measure() drops sizes from the previous geometry;
  // rows that are not mounted keep the snapshot instead of falling back to an estimate.
  const layoutMeasureKeyRef = useRef<string | null>(null)
  useLayoutEffect(() => {
    const instance = virtualizerRef.current
    const key = `${conversationId ?? ''}:${contentWidth}`
    const previous = layoutMeasureKeyRef.current
    layoutMeasureKeyRef.current = key
    if (!instance || !contentEl || previous === null || previous === key) return
    const onChange = instance.options.onChange
    instance.options.onChange = (next) => onChange(next, false)
    try {
      remeasureMountedChatRows(instance, mountedVirtualRows())
    } finally {
      instance.options.onChange = onChange
    }
  }, [contentEl, contentWidth, conversationId, mountedVirtualRows])
  useLayoutEffect(() => { restoreWidthAnchor(virtualizer) })
  // Late content (hydrated code, mermaid, images) grows a row without a new
  // ResizeObserver entry when the box was already that tall at observe time,
  // or when the entry never arrives. Re-read offsetHeight for that row only.
  useEffect(() => {
    const root = contentEl
    if (!root) return
    const remeasure = (target: EventTarget | Node | null) => {
      const element = target instanceof Element ? target : target instanceof Node ? target.parentElement : null
      const row = element?.closest<HTMLDivElement>('[data-index]')
      if (row) correctMountedRows([row])
    }
    let frame = 0
    const pendingLoads = new Set<EventTarget>()
    const onLoad = (event: Event) => {
      if (event.target) pendingLoads.add(event.target)
      if (frame) return
      frame = requestAnimationFrame(() => {
        frame = 0
        const targets = [...pendingLoads]
        pendingLoads.clear()
        for (const target of targets) remeasure(target)
      })
    }
    root.addEventListener('load', onLoad, true)
    const observer = new MutationObserver((mutations) => {
      const rows = new Set<HTMLDivElement>()
      for (const mutation of mutations) {
        if (mutation.type === 'attributes') {
          const row = (mutation.target instanceof Element ? mutation.target : null)?.closest<HTMLDivElement>('[data-index]')
          if (row) rows.add(row)
          continue
        }
        for (const node of mutation.addedNodes) {
          const element = node instanceof Element ? node : null
          if (!element) continue
          // Live tokens sit outside virtual rows. Skip them before scanning
          // descendants for a table or code block that just finished loading.
          if (element.hasAttribute('data-index')) continue
          const row = element.closest<HTMLDivElement>('[data-index]')
          if (!row) continue
          if (!element.matches('table, pre, figure, img') && !element.querySelector('table, pre, figure, img')) continue
          rows.add(row)
        }
      }
      if (rows.size > 0) correctMountedRows([...rows])
    })
    observer.observe(root, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ['data-chat-heavy-hydrated', 'data-chat-async-pending'],
    })
    return () => {
      if (frame) cancelAnimationFrame(frame)
      root.removeEventListener('load', onLoad, true)
      observer.disconnect()
    }
  }, [contentEl, correctMountedRows])

  useLayoutEffect(() => {
    committedConversationRef.current = conversationId
    committedSavedRef.current = false
    saveMeasurementSnapshotRef.current = () => {
      if (!viewportEl) return
      if (conversationId) {
        const scrollTop = viewportEl.scrollTop
        const anchor = virtualizer.getVirtualItems().find(row => {
          const kind = itemAt(row.index)?.kind
          return row.end > scrollTop && kind !== 'spacer'
        })
        const item = anchor ? itemAt(anchor.index) : null
        const following = followHandle.isFollowing()
        const livePosition = following ? null : captureLiveReadingPosition(viewportEl, layoutKey)
        rememberChatReadingPosition(conversationId, livePosition ?? {
          following,
          rowKey: item ? readingRowKey(item) : null,
          anchorMessageId: item?.kind === 'agent-handoff' ? item.handoff.after_message_id : item?.kind === 'message' || item?.kind === 'interruption' ? item.message.id : item?.kind === 'group'
            ? item.messages[0].id : item && 'boundary' in item ? messages[item.boundary.afterIndex]?.id
              : undefined,
          rowRevision: item ? rowRevision(item, chatMessageReadingRevision) : null,
          rowOffset: anchor ? scrollTop - anchor.start : 0,
          scrollTop,
          layoutKey,
        })
      }
      saveMeasurementSnapshot(
        conversationId,
        layoutKey,
        measurementRevision,
        virtualizer.takeSnapshot(),
      )
    }
  })
  // Passive unmount cleanup runs after the viewport is detached, when browsers
  // report scrollTop = 0. Capture while the old DOM still has valid geometry.
  useLayoutEffect(() => () => saveMeasurementSnapshotRef.current(), [])

  const pageAnchorRef = useRef<{ key: string; revision: string; offset: number } | null>(null)
  const historyNavigationRef = useRef<AbortController | null>(null)
  const wheelHistoryEdgeRef = useRef<'gap-start' | 'gap-end' | null>(null)
  const cancelHistoryNavigation = useCallback(() => {
    historyNavigationRef.current?.abort()
    historyNavigationRef.current = null
  }, [])
  useEffect(() => {
    wheelHistoryEdgeRef.current = null
    return cancelHistoryNavigation
  }, [cancelHistoryNavigation, conversationId])
  const previousHistoryRef = useRef({ conversationId, historyStart, historyGap })
  const capturePageAnchor = useCallback((edge?: 'older' | 'gap-start' | 'gap-end') => {
    if (!viewportEl || (!historyGap && historyStart === 0)) return
    // Use the measurement at the actual offset, as ZCode does. The mounted
    // overscan window can still describe the previous position during a wheel.
    const atOffset = virtualizer.getVirtualItemForOffset(viewportEl.scrollTop)
    // A large scroll can cross the boundary in one frame. Keep the anchor on
    // the side being extended so the new page stays within the reader's reach.
    let row = atOffset
    if (row && gapIndex !== null) {
      if (edge === 'gap-start' && row.index >= gapIndex) row = virtualizer.measurementsCache[gapIndex - 1]
      if (edge === 'gap-end' && row.index < gapIndex) row = virtualizer.measurementsCache[gapIndex]
    }
    if (!row || itemAt(row.index)?.kind === 'spacer') {
      row = virtualizer.measurementsCache.find(item => item.end > viewportEl.scrollTop && itemAt(item.index)?.kind !== 'spacer')
    }
    const item = row ? itemAt(row.index) : null
    if (row && item) pageAnchorRef.current = {
      key: item.key, revision: measurementKey(item), offset: viewportEl.scrollTop - row.start,
    }
  }, [gapIndex, historyGap, historyStart, itemAt, viewportEl, virtualizer])
  const olderHistoryRequestRef = useRef<{ conversationId: string | null | undefined } | null>(null)
  const requestHistory = useCallback((edge: 'older' | 'gap-start' | 'gap-end') => {
    if (!viewportEl || !onLoadHistory || (edge === 'older' ? historyStart === 0 : !historyGap)
      || (olderHistoryRequestRef.current && olderHistoryRequestRef.current.conversationId === conversationId)) return
    cancelHistoryNavigation()
    capturePageAnchor(edge)
    followHandle.releaseFollow()
    const request = { conversationId }
    olderHistoryRequestRef.current = request
    void (async () => {
      try {
        await onLoadHistory(edge)
      } finally {
        if (olderHistoryRequestRef.current === request) olderHistoryRequestRef.current = null
      }
    })()
  }, [cancelHistoryNavigation, capturePageAnchor, conversationId, followHandle, historyGap, historyStart, onLoadHistory, viewportEl])

  // ZCode prefetches two viewports before the loaded history edge. Keep paging
  // out of initial bottom restoration and explicit message-navigation holds.
  const prefetchOlderHistory = useCallback((allowUnscrollable = false) => {
    if (!viewportEl || (followHandle.isFollowing() && !allowUnscrollable) || navigationLockRef.current
      || historyNavigationRef.current) return
    const threshold = Math.max(64, viewportEl.clientHeight * 2)
    if (historyStart > 0 && viewportEl.scrollTop <= 64) {
      requestHistory('older')
      return
    }
    if (gapIndex !== null) {
      const boundary = virtualizer.measurementsCache[gapIndex]?.start ?? virtualizer.getTotalSize()
      if (boundary <= viewportEl.scrollTop + viewportEl.clientHeight + threshold
        && boundary >= viewportEl.scrollTop - threshold) {
        requestHistory(wheelHistoryEdgeRef.current ?? (viewportEl.scrollTop <= boundary ? 'gap-start' : 'gap-end'))
        return
      }
    }
    if (viewportEl.scrollTop <= threshold) requestHistory('older')
  }, [followHandle, gapIndex, historyStart, requestHistory, viewportEl, virtualizer])

  useLayoutEffect(() => {
    const previous = previousHistoryRef.current
    previousHistoryRef.current = { conversationId, historyStart, historyGap }
    if (previous.conversationId !== conversationId) {
      pageAnchorRef.current = null
      return
    }
    if ((historyStart >= previous.historyStart && historyGap === previous.historyGap) || !pageAnchorRef.current) return
    const anchor = pageAnchorRef.current
    pageAnchorRef.current = null
    if (followHandle.isFollowing()) return
    const index = historyItems.findIndex((item) => item.key === anchor.key
      && measurementKey(item) === anchor.revision)
    if (index < 0) return
    // Ref measurements may have invalidated cached positions in this commit.
    // ZCode resolves total size before reading the prepend anchor as well.
    virtualizer.getTotalSize()
    const start = virtualizer.measurementsCache[index]?.start
      ?? virtualizer.getOffsetForIndex(index, 'start')?.[0]
    if (start !== undefined && viewportEl) {
      followHandle.restoreReadingPosition(start + anchor.offset)
      // Row measurements can arrive before the browser's scroll event. Use the
      // restored position when deciding which height changes need compensation.
      syncVirtualOffsetRef.current?.(viewportEl.scrollTop)
    }
  }, [conversationId, followHandle, historyGap, historyItems, historyStart, viewportEl, virtualizer])

  useLayoutEffect(() => {
    if (!contentEl || !isChatPerfProbeEnabled()) return
    recordChatPerfSample({
      name: 'message-list-window',
      durationMs: 0,
      mountedRows: contentEl.querySelectorAll('[data-chat-message-list-item]').length,
      domNodes: contentEl.querySelectorAll('*').length,
      detail: `${conversationId ?? 'empty'}:history=${historyItems.length}:visible=${virtualItems.length}`,
    })
  }, [contentEl, conversationId, historyItems.length, virtualItems.length])

  const loadedNavigatorNodes = useMemo(() => {
    if (settledTimeline) return settledTimeline.loadedNavigatorNodes
    // targetRenderIndex 仍是「全历史逻辑下标」，导航时用 data-chat-row-index 查找。
    return buildMessageNavigatorNodes({ folded, boundaries, clearBoundaries, renderIndexByKey })
  }, [boundaries, clearBoundaries, folded, renderIndexByKey, settledTimeline])
  const navigatorNodes = useMemo(() => {
    if ((!historyGap && historyStart === 0) || historyDirectory.length === 0) return loadedNavigatorNodes
    const loadedById = new Map(loadedNavigatorNodes.map((node) => [node.id, node]))
    const visibleDirectory = historyDirectory.filter(entry => entry.kind !== 'turn' || !isRetiredBotRelayTitle(entry.title, Boolean(botId)))
    const directoryNodes: MessageNavigatorNode[] = visibleDirectory.map((entry) => {
      const loaded = loadedById.get(entry.id)
      if (loaded) return loaded
      if (entry.kind === 'turn') return {
        kind: 'turn', id: entry.id, userMessageId: entry.message_id,
        targetRenderIndex: -1, title: entry.title, answerPreview: entry.answer_preview ?? '', modelLabel: '',
      }
      return {
        kind: entry.kind, id: entry.id, targetRenderIndex: -1,
        title: entry.title, answerPreview: entry.answer_preview ?? '', modelLabel: '',
      }
    })
    const directoryIds = new Set(historyDirectory.map((entry) => entry.id))
    return [...directoryNodes, ...loadedNavigatorNodes.filter((node) => !directoryIds.has(node.id))]
  }, [botId, historyDirectory, historyGap, historyStart, loadedNavigatorNodes])
  const outlineRenderIndexByOwner = useMemo(() => {
    if (settledTimeline) return settledTimeline.outlineRenderIndexByOwner
    const indexByOwner = new Map<string, number>()
    historyItems.forEach((item, index) => {
      if (item.kind === 'message' && item.message.role === 'assistant') {
        indexByOwner.set(item.message.id, index)
      }
      if (item.kind === 'group') {
        for (const message of item.messages) indexByOwner.set(message.id, index)
      }
    })
    return indexByOwner
  }, [historyItems, settledTimeline])
  navigatorNodesRef.current = loadedNavigatorNodes
  const navigatorTurnCount = (paged ? historyTurnCount : undefined) ?? navigatorNodes.reduce(
    (count, node) => count + (node.kind === 'turn' ? 1 : 0),
    0,
  )
  // 标题目录在第一轮即可出现，也需要滚动同步；两个导航器都没有时才跳过测量。
  const navigatorEnabledRef = useRef(false)
  navigatorEnabledRef.current = navigatorTurnCount >= MESSAGE_NAVIGATOR_MIN_TURNS || navOverlayStore.hasMultiHeadingOwners()

  const updateActiveNavigatorNode = useCallback((nodeId: string | null) => {
    navOverlayStore.setActiveNavigatorNode(nodeId)
  }, [navOverlayStore])

  const updateVisibleNavigatorNodes = useCallback((nodeIds: string[]) => {
    navOverlayStore.setVisibleNavigatorNodes(nodeIds)
  }, [navOverlayStore])

  const pendingOutlineSyncRafRef = useRef<number | null>(null)
  const syncNavigatorFromDomRef = useRef<() => void>(() => {})

  const handleOutlineSourceChange = useCallback((update: MarkdownOutlineSourceUpdate) => {
    const shouldSyncHeadingOutline = navOverlayStore.updateOutlineSource(update)
    navigatorEnabledRef.current = navigatorEnabledRef.current || navOverlayStore.hasMultiHeadingOwners()
    if (shouldSyncHeadingOutline && pendingOutlineSyncRafRef.current === null) {
      pendingOutlineSyncRafRef.current = requestAnimationFrame(() => {
        pendingOutlineSyncRafRef.current = null
        syncNavigatorFromDomRef.current()
      })
    }
  }, [navOverlayStore])

  const cancelNavigatorSettle = useCallback(() => {
    if (navigatorSettleRafRef.current !== null) {
      cancelAnimationFrame(navigatorSettleRafRef.current)
      navigatorSettleRafRef.current = null
    }
  }, [])

  const cancelNavigatorUnlock = useCallback(() => {
    if (navigatorUnlockRafRef.current !== null) {
      cancelAnimationFrame(navigatorUnlockRafRef.current)
      navigatorUnlockRafRef.current = null
    }
    navigatorUnlockGenerationRef.current += 1
  }, [])

  const setNavigationLock = useCallback((locked: boolean) => {
    navigationLockRef.current = locked
    setNavigatorLockActive((current) => (current === locked ? current : locked))
  }, [])

  const endNavigatorSession = useCallback((generation: number) => {
    if (generation !== navigatorSettleGenerationRef.current) return
    const restoredReadingPosition = navigatorHoldRef.current?.rowOffset != null
    setReasoningReveal(reveal => reveal?.generation === generation ? null : reveal)
    const hadBottomHold = bottomHoldRef.current != null
    navigatorHoldRef.current = null
    bottomHoldRef.current = null
    navigatorFrozenScrollTopRef.current = null
    if (forceMountRenderIndexRef.current != null) {
      setForceMountRenderIndex(null)
    }
    endMessageNavigationHydrate(generation)
    // The reserve already transferred at settle; refresh it after media hydrates.
    if (hadBottomHold) {
      setReserveEpoch((value) => value + 1)
    }
    cancelNavigatorUnlock()
    // A restored reader needs normal width and row compensation as soon as
    // the hold stops aligning its row. A late ResizeObserver may run next.
    if (restoredReadingPosition) {
      setNavigationLock(false)
      return
    }
    // force-mount 拆除后还可能有迟到测高；锁多留几帧再开。
    const unlockGeneration = navigatorUnlockGenerationRef.current
    let remaining = NAVIGATOR_UNLOCK_FRAMES
    const unlockTick = () => {
      navigatorUnlockRafRef.current = null
      if (unlockGeneration !== navigatorUnlockGenerationRef.current) return
      if (generation !== navigatorSettleGenerationRef.current) return
      remaining -= 1
      if (remaining <= 0) {
        setNavigationLock(false)
        return
      }
      navigatorUnlockRafRef.current = requestAnimationFrame(unlockTick)
    }
    navigatorUnlockRafRef.current = requestAnimationFrame(unlockTick)
  }, [cancelNavigatorUnlock, setNavigationLock])

  const clearNavigatorPrepare = useCallback(() => {
    cancelNavigatorSettle()
    cancelNavigatorUnlock()
    setNavigationLock(false)
    setReasoningReveal(null)
    const hadBottomHold = bottomHoldRef.current != null
    navigatorHoldRef.current = null
    bottomHoldRef.current = null
    navigatorFrozenScrollTopRef.current = null
    headingNavigationTargetRef.current = null
    if (forceMountRenderIndexRef.current != null) {
      setForceMountRenderIndex(null)
    }
    if (hadBottomHold) {
      setReserveEpoch((value) => value + 1)
    }
  }, [cancelNavigatorSettle, cancelNavigatorUnlock, setNavigationLock])



  const alignViewportToRowIndex = useCallback((targetRenderIndex: number) => {
    const el = scrollRef.current
    const row = contentEl?.querySelector(
      `[data-chat-row-index="${targetRenderIndex}"]`,
    ) as HTMLElement | null
    if (!row || !el) return false
    const nextOffset =
      row.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop
    // 只滚这个视口。scrollIntoView 会连带滚动所有可滚祖先。
    if (Math.abs(el.scrollTop - nextOffset) > NAVIGATOR_ALIGN_EPSILON_PX) {
      followHandle.scrollToOffset(nextOffset)
    }
    return true
  }, [contentEl, followHandle])

  const alignViewportToHeading = useCallback((anchorId: string, sourceId: string) => {
    const el = scrollRef.current
    // A recycled process block reserves its height. Align there first so the
    // observer mounts the Markdown, then the navigation hold aligns its heading.
    const heading = contentEl?.querySelector<HTMLElement>(`#${CSS.escape(anchorId)}`)
      ?? contentEl?.querySelector<HTMLElement>(`[data-chat-work-sources~="${CSS.escape(encodeURIComponent(sourceId))}"]`)
    if (!heading || !el) return false
    const column = heading.closest<HTMLElement>('.chat-message-group-col-body')
    if (column) {
      column.scrollTop += heading.getBoundingClientRect().top - column.getBoundingClientRect().top - HEADING_NAVIGATOR_TOP_INSET_PX
    }
    const nextOffset = Math.max(
      0,
      heading.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop - HEADING_NAVIGATOR_TOP_INSET_PX,
    )
    if (Math.abs(el.scrollTop - nextOffset) > NAVIGATOR_ALIGN_EPSILON_PX) {
      followHandle.scrollToOffset(nextOffset)
    }
    return true
  }, [contentEl, followHandle])

  const getNavigationRow = useCallback((targetRenderIndex: number | null) => contentEl?.querySelector<HTMLElement>(
    targetRenderIndex === null ? '[data-chat-live-reading-row]' : `[data-chat-row-index="${targetRenderIndex}"]`,
  ), [contentEl])

  const alignViewportToNavigationTarget = useCallback((
    targetRenderIndex: number | null, rowOffset: number | null = null, readingBlock?: ChatReadingBlock,
  ) => {
    if (rowOffset !== null) {
      const el = scrollRef.current
      const element = getNavigationRow(targetRenderIndex)
      if (el && element && (readingBlock || targetRenderIndex === null)) {
        const block = readingBlock && resolveChatReadingBlock(element, readingBlock)
        const top = (block?.element ?? element).getBoundingClientRect().top - el.getBoundingClientRect().top
        followHandle.scrollToOffset(el.scrollTop + top + (block?.offset ?? rowOffset))
        return true
      }
      if (targetRenderIndex === null) return false
      virtualizer.getTotalSize()
      const row = virtualizer.measurementsCache[targetRenderIndex]
      if (!row) return false
      followHandle.scrollToOffset(row.start + rowOffset)
      return true
    }
    if (targetRenderIndex === null) return false
    const target = headingNavigationTargetRef.current
    if (target?.targetIndex === targetRenderIndex && alignViewportToHeading(target.anchorId, target.sourceId)) return true
    return alignViewportToRowIndex(targetRenderIndex)
  }, [alignViewportToHeading, alignViewportToRowIndex, followHandle, getNavigationRow, virtualizer])

  const rowHasPendingMedia = useCallback((row: HTMLElement) => {
    if (row.querySelector(NAVIGATOR_PENDING_SELECTOR)) return true
    // 只等「还在加载」的图片。complete && naturalWidth===0 是坏图/空图终态，
    // 再当 pending 会把导航/回底 hold 拖满帧预算，跳转发粘。
    const images = row.querySelectorAll('img')
    for (const image of images) {
      if (!image.complete) return true
    }
    return false
  }, [])


  const readNavigatorTargetMetrics = useCallback((
    targetRenderIndex: number | null, rowOffset: number | null = null, readingBlock?: ChatReadingBlock,
  ) => {
    const el = scrollRef.current
    const row = getNavigationRow(targetRenderIndex)
    if (!row || !el) {
      return { ready: false as const, height: 0, offsetPx: Number.POSITIVE_INFINITY }
    }
    if (rowHasPendingMedia(row)) {
      return { ready: false as const, height: 0, offsetPx: Number.POSITIVE_INFINITY }
    }
    const rowRect = row.getBoundingClientRect()
    const viewportRect = el.getBoundingClientRect()
    const height = rowRect.height
    if (!(height > 0)) {
      return { ready: false as const, height: 0, offsetPx: Number.POSITIVE_INFINITY }
    }
    const headingTarget = headingNavigationTargetRef.current
    const heading = headingTarget?.targetIndex === targetRenderIndex
      ? row.querySelector<HTMLElement>(`#${CSS.escape(headingTarget.anchorId)}`)
      : null
    // Heading jumps settle at the heading, rather than waiting for the whole
    // answer's top to align (which never happens for a heading midway down it).
    const block = readingBlock && resolveChatReadingBlock(row, readingBlock)
    if (block?.pending) return { ready: false as const, height, offsetPx: Number.POSITIVE_INFINITY }
    const desiredOffset = rowOffset !== null
      ? Math.max(0, Math.min(el.scrollHeight - el.clientHeight, (block
        ? block.element.getBoundingClientRect().top + block.offset : rowRect.top + rowOffset) - viewportRect.top + el.scrollTop))
      : heading
        ? Math.max(0, Math.min(el.scrollHeight - el.clientHeight,
          heading.getBoundingClientRect().top - viewportRect.top + el.scrollTop - HEADING_NAVIGATOR_TOP_INSET_PX))
        : null
    return {
      ready: true as const,
      height,
      offsetPx: desiredOffset == null ? Math.abs(rowRect.top - viewportRect.top) : Math.abs(el.scrollTop - desiredOffset),
    }
  }, [getNavigationRow, rowHasPendingMedia])

  /**
   * 先渲染后跳转：
   * 1. 准备阶段：强制挂载目标邻域 + eager hydrate。**不锁**测高补偿，
   *    让当前阅读位置保持稳定（锁住反而会和 force-mount 测高打架上下抽）。
   * 2. 就绪后上锁，只在 useLayoutEffect 里跳一次。
   * 3. hold：paint 前钉住，直到 offset/高度/totalSize 都稳定。
   */

  const prepareThenJumpToNavigatorNode = useCallback((
    generation: number,
    targetRenderIndex: number,
    focusMessageId?: string,
  ) => {
    cancelNavigatorSettle()
    // 准备阶段明确解锁：force-mount 上方行测高需要 shouldAdjust 保住当前画面。
    setNavigationLock(false)
    navigatorHoldRef.current = null
    navigatorFrozenScrollTopRef.current = null
    let frames = 0
    let previousHeight = -1
    let stableFrames = 0

    const startHold = () => {
      if (generation !== navigatorSettleGenerationRef.current) return
      // 从这一刻起锁住测高改 scroll；真正的跳转只发生在 layout（paint 前）。
      bottomHoldRef.current = null
      setNavigationLock(true)
      navigatorFrozenScrollTopRef.current = null
      navigatorHoldRef.current = {
        generation,
        targetIndex: targetRenderIndex,
        rowOffset: null,
        focusMessageId,
        frames: 0,
        stable: 0,
        jumped: false,
        lastHeight: -1,
        lastTotalSize: -1,
      }
      setNavigatorHoldEpoch((value) => value + 1)
    }


    const tick = () => {
      navigatorSettleRafRef.current = null
      if (generation !== navigatorSettleGenerationRef.current) return

      frames += 1

      const { ready, height } = readNavigatorTargetMetrics(targetRenderIndex)
      if (!ready) {
        previousHeight = -1
        stableFrames = 0
        if (frames < NAVIGATOR_SETTLE_MAX_FRAMES) {
          navigatorSettleRafRef.current = requestAnimationFrame(tick)
        } else {
          startHold()
        }
        return
      }

      if (height === previousHeight) stableFrames += 1
      else {
        previousHeight = height
        stableFrames = 0
      }

      if (stableFrames >= NAVIGATOR_SETTLE_STABLE_FRAMES || frames >= NAVIGATOR_SETTLE_MAX_FRAMES) {
        startHold()
        return
      }
      navigatorSettleRafRef.current = requestAnimationFrame(tick)
    }

    navigatorSettleRafRef.current = requestAnimationFrame(tick)
  }, [
    cancelNavigatorSettle,
    readNavigatorTargetMetrics,
    setNavigationLock,
  ])

  // 跳转后、paint 前钉住目标。邻居 measure → translateY 变时，在用户看见前补 scrollTop。

  useLayoutEffect(() => {
    const hold = navigatorHoldRef.current
    if (!hold) return
    if (hold.generation !== navigatorSettleGenerationRef.current) {
      navigatorHoldRef.current = null
      return
    }

    setNavigationLock(true)
    alignViewportToNavigationTarget(hold.targetIndex, hold.rowOffset, hold.readingBlock)
    if (!hold.jumped && hold.focusMessageId) {
      const target = contentEl?.querySelector<HTMLElement>(
        `[data-message-id="${CSS.escape(hold.focusMessageId)}"]`,
      )
      if (target) {
        const columns = target.closest<HTMLElement>('.chat-message-group')
        if (columns) {
          const area = columns.getBoundingClientRect()
          const column = target.getBoundingClientRect()
          if (column.left < area.left || column.right > area.right) {
            columns.scrollLeft += column.left - area.left
          }
        }
        if (target.classList.contains('kv-search-focus-flash')) {
          target.classList.remove('kv-search-focus-flash')
          target.getBoundingClientRect()
        }
        target.classList.add('kv-search-focus-flash')
      }
    }
    hold.jumped = true
    hold.frames += 1

    const metrics = readNavigatorTargetMetrics(hold.targetIndex, hold.rowOffset, hold.readingBlock)
    const totalSize = virtualizer.getTotalSize()
    const geometryStable = metrics.ready
      && metrics.offsetPx <= NAVIGATOR_ALIGN_EPSILON_PX
      && metrics.height === hold.lastHeight
      && totalSize === hold.lastTotalSize
      && hold.lastHeight > 0

    if (metrics.ready) {
      hold.lastHeight = metrics.height
      hold.lastTotalSize = totalSize
    }

    if (geometryStable) hold.stable += 1
    else hold.stable = 0

    if (hold.stable >= NAVIGATOR_HOLD_STABLE_FRAMES || hold.frames >= NAVIGATOR_HOLD_MAX_FRAMES) {
      endNavigatorSession(hold.generation)
      return
    }

    const raf = requestAnimationFrame(() => {
      if (navigatorHoldRef.current?.generation === hold.generation) {
        setNavigatorHoldEpoch((value) => value + 1)
      }
    })
    return () => cancelAnimationFrame(raf)
  }, [
    alignViewportToNavigationTarget,
    contentEl,
    endNavigatorSession,
    navigatorHoldEpoch,
    readNavigatorTargetMetrics,
    setNavigationLock,
    virtualItems,
    virtualizer,
  ])


  const navigateToNavigatorNode = useCallback((node: MessageNavigatorNode) => {
    cancelHistoryNavigation()
    pageAnchorRef.current = null
    // 跳到上方消息：先脱离跟随，否则跟随纠正器会把视口又钉回底部。
    followHandle.releaseFollow()
    headingNavigationTargetRef.current = null
    updateActiveNavigatorNode(node.id)

    if (node.targetRenderIndex < 0 || node.targetRenderIndex >= historyItems.length) {
      const entry = historyDirectory.find((item) => item.id === node.id)
      let targetId = entry?.message_id ?? (node.kind === 'turn' ? node.userMessageId : null)
      if (entry?.kind === 'compaction') targetId = `compaction-summary-${entry.id.slice('compaction-'.length)}`
      if (entry?.kind === 'clear') targetId = `context-clear-divider-${entry.id.slice('clear-'.length)}`
      if (targetId && conversationId) {
        const request = new AbortController()
        historyNavigationRef.current = request
        void onFocusHistoryMessage?.(conversationId, targetId, request.signal, entry?.message_id)
      }
      return
    }

    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    clearNavigatorPrepare()
    // 准备阶段不锁；force-mount 后由 virtualizer 自己补偿当前画面。
    setForceMountRenderIndex(node.targetRenderIndex)

    // 先渲染（当前画面不动），就绪后在 layout 里跳一次并 hold 消抽搐。
    prepareThenJumpToNavigatorNode(generation, node.targetRenderIndex)
  }, [
    cancelHistoryNavigation,
    clearNavigatorPrepare,
    followHandle,
    historyItems.length,
    historyDirectory,
    conversationId,
    onFocusHistoryMessage,
    prepareThenJumpToNavigatorNode,
    updateActiveNavigatorNode,
  ])

  const navigateToOutlineHeading = useCallback((item: MarkdownHeadingOutlineItem) => {
    cancelHistoryNavigation()
    const targetIndex = outlineRenderIndexByOwner.get(navOverlayStore.getActiveOutlineOwnerId() ?? '')
    if (targetIndex == null || targetIndex < 0 || targetIndex >= historyItems.length) return
    followHandle.releaseFollow()
    navOverlayStore.setActiveOutlineAnchor(item.anchorId)
    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    clearNavigatorPrepare()
    headingNavigationTargetRef.current = { anchorId: item.anchorId, sourceId: item.sourceId, targetIndex }
    setForceMountRenderIndex(targetIndex)
    prepareThenJumpToNavigatorNode(generation, targetIndex)
  }, [
    cancelHistoryNavigation,
    clearNavigatorPrepare,
    followHandle,
    historyItems.length,
    navOverlayStore,
    outlineRenderIndexByOwner,
    prepareThenJumpToNavigatorNode,
  ])


  useEffect(() => () => {
    clearNavigatorPrepare()
    resetMessageNavigationStore()
  }, [clearNavigatorPrepare])

  useLayoutEffect(() => {
    // 切换会话时清掉上一会话未完成的 settle，避免 eager / force-mount 残留；在 paint 前完成，
    // 新会话首帧不带旧会话的导航高亮、强制挂载行或右键菜单。
    clearNavigatorPrepare()
    setTemporaryTurnWork(current => current?.conversationId === conversationId ? current : null)
    resetMessageNavigationStore()
    headingNavigationTargetRef.current = null
    updateActiveNavigatorNode(null)
    updateVisibleNavigatorNodes([])
    // Sources unregister on unmount. Clearing here would also erase the new
    // timeline registered by child layout effects in this same commit.
    navOverlayStore.setActiveOutline(null, null)
    setMsgMenu(null)
  }, [clearNavigatorPrepare, conversationId, navOverlayStore, updateActiveNavigatorNode, updateVisibleNavigatorNodes])

  const handledFocusRef = useRef<{ conversationId: string; messageId: string } | null>(null)
  const [focusedGroupAnswer, setFocusedGroupAnswer] = useState<{
    conversationId: string; groupId: string; messageId: string
  } | null>(null)
  const selectGroupAnswer = useCallback((groupId: string, messageId: string) => {
    setFocusedGroupAnswer(current => current?.groupId === groupId ? null : current)
    onSetGroupSelection?.(groupId, messageId)
  }, [onSetGroupSelection])
  const focusedTurnWork = focusMessageId ? workByMessageId.get(focusMessageId) : undefined
  const focusTargetIndex = useMemo(() => focusMessageId ? historyItems.findIndex(item =>
    item.key === focusMessageId
    || (item.kind === 'message' && item.message.id === focusMessageId)
    || (item.kind === 'group' && item.messages.some(message => message.id === focusMessageId))
  ) : -1, [focusMessageId, historyItems])
  const focusWaitingForLive = Boolean(focusMessageId && (
    (liveItem?.kind === 'streaming' && liveItem.messageId === focusMessageId)
    || (liveItem?.kind === 'live-group' && liveGroup?.columns.some(column => column.messageId === focusMessageId))
  ))
  useEffect(() => {
    if (!focusMessageId || !conversationId) {
      handledFocusRef.current = null
      return
    }
    if (handledFocusRef.current?.conversationId === conversationId
      && handledFocusRef.current.messageId === focusMessageId) return
    if (focusedTurnWork && (focusReasoning || focusedTurnWork.foldAnswer) && !focusedTurnWork.open) {
      focusedTurnWork.reveal()
      return
    }
    if (focusTargetIndex < 0) {
      if (focusWaitingForLive) return
      handledFocusRef.current = { conversationId, messageId: focusMessageId }
      onFocusMessageHandled?.()
      return
    }

    handledFocusRef.current = { conversationId, messageId: focusMessageId }
    const target = historyItems[focusTargetIndex]
    setFocusedGroupAnswer(target.kind === 'group'
      ? { conversationId, groupId: target.groupId, messageId: focusMessageId } : null)
    followHandle.releaseFollow()
    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    clearNavigatorPrepare()
    if (focusReasoning) setReasoningReveal({ messageId: focusMessageId, generation })
    setForceMountRenderIndex(focusTargetIndex)
    prepareThenJumpToNavigatorNode(generation, focusTargetIndex, focusMessageId)
    onFocusMessageHandled?.()
  }, [
    clearNavigatorPrepare,
    conversationId,
    focusMessageId,
    focusReasoning,
    focusTargetIndex,
    focusWaitingForLive,
    focusedTurnWork,
    followHandle,
    historyItems,
    onFocusMessageHandled,
    prepareThenJumpToNavigatorNode,
  ])








  /**
   * 回到底部：同样走「eager hydrate + 钉底 hold」。
   * 从历史中部一键到底时，尾部消息（尤其代码块）才挂载；若延迟 hydrate，
   * scrollHeight 会在落地后猛涨，贴底 pin 连跳几次就是抽一下。
   */
  const handleJumpToBottom = useCallback(() => {
    setLiveTransitionReading({ conversationId, position: null })
    setTemporaryTurnWork(null)
    pageAnchorRef.current = null
    cancelHistoryNavigation()
    cancelNavigatorSettle()
    navigatorHoldRef.current = null
    navigatorFrozenScrollTopRef.current = null

    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    setNavigationLock(true)

    // 强制挂载尾部邻域（含 live 行），让代码块在钉底前就按真高度量好。
    const tailIndex = historyItems.length - 1
    if (tailIndex >= 0) {
      setForceMountRenderIndex(tailIndex)
    }

    followHandle.jumpToBottom()
    bottomHoldRef.current = {
      generation,
      frames: 0,
      stable: 0,
      lastScrollHeight: -1,
    }
    setBottomHoldEpoch((value) => value + 1)
  }, [
    cancelHistoryNavigation,
    cancelNavigatorSettle,
    conversationId,
    followHandle,
    historyItems.length,
    setNavigationLock,
  ])

  // 「回到底部」落地 hold：paint 前连续钉底，直到 scrollHeight / 重内容稳定。
  useLayoutEffect(() => {
    const hold = bottomHoldRef.current
    if (!hold) return
    if (hold.generation !== navigatorSettleGenerationRef.current) {
      bottomHoldRef.current = null
      return
    }

    setNavigationLock(true)
    hold.frames += 1

    const viewport = scrollRef.current
    if (viewport) {
      const preGap = Math.max(0, viewport.scrollHeight - viewport.scrollTop - viewport.clientHeight)
      // Only hard-pin when actually off-bottom. Pinning every frame at gap≈0
      // forces scrollTop writes that read as a settle flash.
      if (preGap > 12) followHandle.jumpToBottom()
      else followHandle.pinIfFollowing()
    }
    if (!viewport) {
      if (hold.frames >= NAVIGATOR_HOLD_MAX_FRAMES) {
        endNavigatorSession(hold.generation)
      } else {
        const raf = requestAnimationFrame(() => {
          if (bottomHoldRef.current?.generation === hold.generation) {
            setBottomHoldEpoch((value) => value + 1)
          }
        })
        return () => cancelAnimationFrame(raf)
      }
      return
    }

    const scrollHeight = viewport.scrollHeight
    const gap = Math.max(0, scrollHeight - viewport.scrollTop - viewport.clientHeight)
    const pendingHeavy = Boolean(
      contentEl?.querySelector(NAVIGATOR_PENDING_SELECTOR),
    )
    // 尾部已挂载行里若还有未完成图片，高度还会涨。
    let pendingMedia = pendingHeavy
    if (!pendingMedia && contentEl) {
      const rows = contentEl.querySelectorAll<HTMLElement>('[data-chat-row-index]')
      const start = Math.max(0, rows.length - 12)
      for (let index = start; index < rows.length; index += 1) {
        if (rowHasPendingMedia(rows[index])) {
          pendingMedia = true
          break
        }
      }
    }

    const geometryStable = !pendingMedia
      && gap <= 12
      && scrollHeight === hold.lastScrollHeight
      && scrollHeight > 0

    hold.lastScrollHeight = scrollHeight
    if (geometryStable) hold.stable += 1
    else hold.stable = 0

    if (hold.stable >= NAVIGATOR_HOLD_STABLE_FRAMES || hold.frames >= NAVIGATOR_HOLD_MAX_FRAMES) {
      endNavigatorSession(hold.generation)
      return
    }

    const raf = requestAnimationFrame(() => {
      if (bottomHoldRef.current?.generation === hold.generation) {
        setBottomHoldEpoch((value) => value + 1)
      }
    })
    return () => cancelAnimationFrame(raf)
  }, [
    bottomHoldEpoch,
    contentEl,
    endNavigatorSession,
    followHandle,
    historySize,
    rowHasPendingMedia,
    setNavigationLock,
    virtualItems,
  ])


  const syncHeadingOutlineFromDom = useCallback((readingY: number, viewportTop: number, viewportBottom: number) => {
    const el = scrollRef.current
    if (!el || !navOverlayStore.hasMultiHeadingOwners()) return
    const roots = [...el.querySelectorAll<HTMLElement>('[data-chat-outline-owner]')]
      .filter((root) => navOverlayStore.getOutlineItemsForOwner(root.dataset.chatOutlineOwner ?? '').length >= 2)
      .filter((root) => root.closest('[data-chat-message-group-focused]')?.getAttribute('data-chat-message-group-focused') !== 'false')
    let target = roots.find((root) => {
      const rect = root.getBoundingClientRect()
      return rect.top <= readingY && rect.bottom >= readingY
    })
    if (!target) {
      target = roots
        .filter((root) => {
          const rect = root.getBoundingClientRect()
          return rect.top >= readingY && rect.top < viewportBottom && rect.bottom > viewportTop
        })
        .sort((left, right) => left.getBoundingClientRect().top - right.getBoundingClientRect().top)[0]
    }
    const ownerMessageId = target?.dataset.chatOutlineOwner ?? null
    if (!target || !ownerMessageId) {
      navOverlayStore.setActiveOutline(null, null)
      return
    }
    const items = navOverlayStore.getOutlineItemsForOwner(ownerMessageId)
    const column = target.closest<HTMLElement>('.chat-message-group-col-body')
    const headingReadingY = column
      ? column.getBoundingClientRect().top + column.clientHeight * 0.3
      : readingY
    let active: MarkdownHeadingOutlineItem | null = null
    for (const node of target.querySelectorAll<HTMLElement>('[data-chat-work-sources], h1[id], h2[id], h3[id]')) {
      const bounds = node.getBoundingClientRect()
      if (node.dataset.chatWorkSources && bounds.bottom <= headingReadingY) {
        // Even an unmounted block above the viewport contributes its last heading.
        const source = node.dataset.chatWorkSources.split(' ').at(-1)!
        active = navOverlayStore.getLastHeadingByEncodedSource(source) ?? active
      } else if (node.id && bounds.top <= headingReadingY) {
        active = navOverlayStore.getHeadingByAnchor(node.id) ?? active
      }
    }
    active ??= items[0] ?? null
    navOverlayStore.setActiveOutline(ownerMessageId, active?.anchorId ?? null)
  }, [navOverlayStore])

  // 滚动监听：优先用 virtualizer 已持有的行偏移更新轮次导航器，避免滚动帧里
  // querySelectorAll + 逐行 getBoundingClientRect 触发强制同步重排。
  // 跟随钉底由 useScrollFollow 独立处理。
  const syncNavigatorFromDom = useCallback(() => {
    const el = scrollRef.current
    if (!el) return
    const { clientHeight, scrollTop, scrollHeight } = el
    if (navOverlayStore.hasMultiHeadingOwners()) {
      const viewportTop = el.getBoundingClientRect().top
      syncHeadingOutlineFromDom(viewportTop + clientHeight * 0.3, viewportTop, viewportTop + clientHeight)
    } else {
      navOverlayStore.setActiveOutline(null, null)
    }
    const viewportEnd = scrollTop + clientHeight
    const readingOffset = scrollTop + clientHeight * 0.3
    let activeIndex: number | null = null
    let firstVisible = Number.POSITIVE_INFINITY
    let lastVisible = -1
    for (const item of virtualizer.getVirtualItems()) {
      if (item.start >= viewportEnd) break
      if (item.end > scrollTop && item.start < viewportEnd) {
        firstVisible = Math.min(firstVisible, item.index)
        lastVisible = Math.max(lastVisible, item.index)
      }
      if (item.start <= readingOffset && item.end >= readingOffset) {
        activeIndex = item.index
      }
    }
    if (activeIndex == null && lastVisible >= 0) activeIndex = lastVisible
    const loadedNodes = navigatorNodesRef.current
    const isAtBottom = scrollHeight - scrollTop - clientHeight <= 1
    if (isAtBottom) {
      updateActiveNavigatorNode(loadedNodes.at(-1)?.id ?? null)
    } else if (activeIndex != null) {
      updateActiveNavigatorNode(activeMessageNavigatorNodeId(loadedNodes, activeIndex))
    }
    if (lastVisible >= 0) {
      updateVisibleNavigatorNodes(visibleMessageNavigatorNodeIds(
        loadedNodes,
        firstVisible,
        lastVisible,
      ))
    }
  }, [navOverlayStore, syncHeadingOutlineFromDom, updateActiveNavigatorNode, updateVisibleNavigatorNodes, virtualizer])
  syncNavigatorFromDomRef.current = syncNavigatorFromDom

  // 滚动回调只保留导航器的低频同步；虚拟窗口和尺寸补偿由同一个 virtualizer 管理。
  // 导航器同步是整列表测量（querySelectorAll + 逐行 gBCR，virtualizer 同帧写过 DOM 时
  // 第一下就是强制 reflow），节流到 NAVIGATOR_SYNC_INTERVAL_MS 一次 + 停下后补一次
  // 尾同步，导航器没渲染时完全不跑。
  const navigatorSyncRafRef = useRef<number | null>(null)
  const navigatorSyncLastTsRef = useRef(0)
  const navigatorSyncTrailingRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const scheduleNavigatorSync = useCallback(() => {
    if (navigatorSyncRafRef.current !== null) return
    navigatorSyncRafRef.current = requestAnimationFrame(() => {
      navigatorSyncRafRef.current = null
      if (!navigatorEnabledRef.current) return
      const now = performance.now()
      if (now - navigatorSyncLastTsRef.current >= NAVIGATOR_SYNC_INTERVAL_MS) {
        navigatorSyncLastTsRef.current = now
        if (navigatorSyncTrailingRef.current !== null) {
          clearTimeout(navigatorSyncTrailingRef.current)
          navigatorSyncTrailingRef.current = null
        }
        syncNavigatorFromDom()
        return
      }
      // 间隔内的滚动只重排尾同步：滚动一停就把最终位置对准。
      if (navigatorSyncTrailingRef.current !== null) clearTimeout(navigatorSyncTrailingRef.current)
      navigatorSyncTrailingRef.current = setTimeout(() => {
        navigatorSyncTrailingRef.current = null
        navigatorSyncLastTsRef.current = performance.now()
        syncNavigatorFromDom()
      }, NAVIGATOR_SYNC_INTERVAL_MS)
    })
  }, [syncNavigatorFromDom])

  useEffect(() => () => {
    if (pendingOutlineSyncRafRef.current !== null) {
      cancelAnimationFrame(pendingOutlineSyncRafRef.current)
      pendingOutlineSyncRafRef.current = null
    }
    if (navigatorSyncRafRef.current !== null) {
      cancelAnimationFrame(navigatorSyncRafRef.current)
      navigatorSyncRafRef.current = null
    }
    if (navigatorSyncTrailingRef.current !== null) {
      clearTimeout(navigatorSyncTrailingRef.current)
      navigatorSyncTrailingRef.current = null
    }
  }, [conversationId])

  const handleNavigatorScroll = useCallback(() => {
    // hold 期间硬钉：消息导航钉目标行；回到底部钉底。
    if (navigationLockRef.current) {
      const bottomHold = bottomHoldRef.current
      if (bottomHold && bottomHold.generation === navigatorSettleGenerationRef.current) {
        followHandle.jumpToBottom()
      } else {
        const hold = navigatorHoldRef.current
        if (hold?.jumped) {
          alignViewportToNavigationTarget(hold.targetIndex, hold.rowOffset, hold.readingBlock)
        }
      }
    } else {
      noteChatViewportScrollActivity()
    }
    if (!followHandle.isFollowing()) capturePageAnchor()
    prefetchOlderHistory()
    scheduleNavigatorSync()
  }, [alignViewportToNavigationTarget, capturePageAnchor, followHandle, prefetchOlderHistory, scheduleNavigatorSync])

  // 用户滚轮 = 用户接管视口。回底/导航 hold 期间若继续硬钉：wheel(up) 先解除跟随，
  // 下一个 scroll 事件又被 handleNavigatorScroll 的 jumpToBottom()（forceFollow）钉回，
  // gap>12 让 hold 的 stable 计数永不累积，拉锯会跑满 NAVIGATOR_HOLD_MAX_FRAMES(28)
  // + NAVIGATOR_UNLOCK_FRAMES(10) ≈ 470ms —— 体感就是「点完回底再上滚被反复拽回」。
  // 阅读位置恢复也在触摸、拖动滚动条和翻页键时立即让出控制权。
  useEffect(() => {
    if (!viewportEl) return
    const takeOver = (event: Event) => {
      if (isNestedColumnInput(event.target, viewportEl)) return false
      wheelHistoryEdgeRef.current = null
      cancelHistoryNavigation()
      if (navigatorHoldRef.current?.rowOffset != null) {
        clearNavigatorPrepare()
        endMessageNavigationHydrate(navigatorSettleGenerationRef.current)
      }
      return true
    }
    const handleWheel = (event: WheelEvent) => {
      if (event.ctrlKey || event.shiftKey || Math.abs(event.deltaY) <= Math.abs(event.deltaX)) return
      if (!takeOver(event)) return
      wheelHistoryEdgeRef.current = event.deltaY > 0 ? 'gap-start' : 'gap-end'
      const sessionActive = navigationLockRef.current
        || navigatorSettleRafRef.current !== null
        || navigatorHoldRef.current !== null
        || bottomHoldRef.current !== null
      if (sessionActive) {
        // A real scroll owns the viewport immediately. Re-arming the delayed
        // unlock on each wheel tick prevents paging during a trackpad gesture.
        clearNavigatorPrepare()
        endMessageNavigationHydrate(navigatorSettleGenerationRef.current)
      }
      // At the top an upward wheel may produce no scroll event; it must still
      // allow retrying a failed page (or reading a window shorter than a screen).
      if (event.deltaY < 0) {
        if (viewportEl.scrollTop <= 0) {
          let target = event.target instanceof Element ? event.target : null
          while (target && target !== viewportEl) {
            // A nested process/code panel may consume the upward gesture.
            if (target instanceof HTMLElement && target.scrollTop > 0
              && target.scrollHeight - target.clientHeight > 4) return
            target = target.parentElement
          }
          prefetchOlderHistory(viewportEl.scrollHeight - viewportEl.clientHeight <= 4)
        }
      }
    }
    viewportEl.addEventListener('wheel', handleWheel, { passive: true })
    viewportEl.addEventListener('pointerdown', takeOver)
    viewportEl.addEventListener('touchstart', takeOver, { passive: true })
    const handleKey = (event: KeyboardEvent) => {
      const target = event.target
      if (target instanceof HTMLElement && (target.isContentEditable || target.matches('input, textarea, select'))) return
      if (['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '].includes(event.key)) takeOver(event)
    }
    window.addEventListener('keydown', handleKey)
    return () => {
      viewportEl.removeEventListener('wheel', handleWheel)
      viewportEl.removeEventListener('pointerdown', takeOver)
      viewportEl.removeEventListener('touchstart', takeOver)
      window.removeEventListener('keydown', handleKey)
    }
  }, [cancelHistoryNavigation, clearNavigatorPrepare, prefetchOlderHistory, viewportEl])


  const handleDisclosureClick = useCallback((event: React.MouseEvent<HTMLDivElement>) => {
    const button = (event.target as Element).closest<HTMLElement>('[data-chat-disclosure]')
    if (!button) return
    // A live disclosure changes content height. Keep the current follow intent
    // so inspecting a tool at the tail does not silently detach the next reply.
    if (streaming && !streamFrozen && followHandle.isFollowing()) return
    cancelHistoryNavigation()
    // Capture runs before the toggle changes height, including keyboard clicks.
    // Reading details takes over from stream following and navigation holds.
    followHandle.releaseFollow()
    clearNavigatorPrepare()
    endMessageNavigationHydrate(navigatorSettleGenerationRef.current)
    const row = button.closest<HTMLElement>('[data-chat-row-index]')
    const index = row ? Number(row.dataset.chatRowIndex) : -1
    disclosureAnchorRef.current = index >= 0
      ? { key: virtualizer.options.getItemKey(index), button }
      : null
  }, [cancelHistoryNavigation, clearNavigatorPrepare, followHandle, streamFrozen, streaming, virtualizer])

  // 消息区右键：读取当前选中文本 + 命中的消息，弹内置菜单。两者都空则不弹（放行给全局屏蔽）。
  const handleContextMenu = useCallback((e: React.MouseEvent) => {
    const selectionText = (window.getSelection()?.toString() ?? '').trim()
    const targetEl = (e.target as Element | null)?.closest?.('[data-message-id]') as HTMLElement | null
    const id = targetEl?.dataset.messageId ?? null
    let messageText: string | null = null
    const isLiveBubble = id === 'streaming-assistant'
      || Boolean(id && liveRowActive && (id === liveMessageId || id === liveRowKey))
    if (isLiveBubble) {
      // 事件发生时再读：列表不订阅逐帧正文。
      messageText = getSnapshot().content.trim() || null
    } else if (id) {
      const message = messages.find((m) => m.id === id)
      if (message && !message.delegation_task_id) messageText = message.content.trim() || null
    }
    if (!selectionText && !messageText) return
    e.preventDefault()
    const left = Math.min(e.clientX, window.innerWidth - 184)
    const top = Math.min(e.clientY, window.innerHeight - 96)
    setMsgMenu({ anchor: { left, top }, selectionText, messageText })
  }, [liveMessageId, liveRowActive, liveRowKey, messages])

  const closeMsgMenu = useCallback(() => setMsgMenu(null), [])

  // 尾部：virtualizer 下方的文档流块。
  // 流式气泡 / 错误 / 状态线 / 发送预留都在这里，历史行不因 token 重测。
  const historySizerRef = useRef<HTMLDivElement | null>(null)
  const tailWrapRef = useRef<HTMLDivElement | null>(null)
  const tailSpacerRef = useRef<HTMLDivElement | null>(null)

  const beginReadingRestore = useCallback((position: ChatReadingPosition, index: number | null) => {
    const start = index === null ? null : virtualizer.measurementsCache[index]?.start
      ?? virtualizer.getOffsetForIndex(index, 'start')?.[0]
    clearNavigatorPrepare()
    widthAnchorRef.current = null
    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    navigatorHoldRef.current = {
      generation, targetIndex: index, rowOffset: position.rowOffset, readingBlock: position.block,
      frames: 0, stable: 0, jumped: false, lastHeight: -1, lastTotalSize: -1,
    }
    setForceMountRenderIndex(index)
    setNavigationLock(true)
    followHandle.restoreReadingPosition(start != null ? start + position.rowOffset : position.scrollTop)
    alignViewportToNavigationTarget(index, position.rowOffset, position.block)
    setNavigatorHoldEpoch(value => value + 1)
  }, [alignViewportToNavigationTarget, clearNavigatorPrepare, followHandle, setNavigationLock, virtualizer, widthAnchorRef])

  const restoredViewRef = useRef<{ conversationId: typeof conversationId; viewport: HTMLDivElement } | null>(null)
  useLayoutEffect(() => {
    if (!viewportEl || !widthReady) return
    if (restoredViewRef.current?.conversationId === conversationId && restoredViewRef.current?.viewport === viewportEl) return
    restoredViewRef.current = { conversationId, viewport: viewportEl }
    if (focusTargetIndex >= 0 || focusWaitingForLive) return
    const saved = rememberedReadingPosition
    if (saved && !saved.following) {
      const index = historyItems.findIndex((item) => readingRowKey(item) === saved.rowKey)
      if (index >= 0 && (!saved.rowRevision || saved.rowRevision === rowRevision(historyItems[index], chatMessageReadingRevision))) {
        beginReadingRestore(saved, index)
        return
      }
      if (liveItem && readingRowKey(liveItem) === saved.rowKey) {
        beginReadingRestore(saved, null)
        return
      }
      if (!saved.rowKey && saved.layoutKey === layoutKey) {
        followHandle.restoreReadingPosition(saved.scrollTop)
        return
      }
    }
    followHandle.stickToBottom()
    const lastNode = navigatorNodesRef.current[navigatorNodesRef.current.length - 1]
    updateActiveNavigatorNode(lastNode?.id ?? null)
    updateVisibleNavigatorNodes(lastNode ? [lastNode.id] : [])
  }, [beginReadingRestore, conversationId, focusTargetIndex, focusWaitingForLive, followHandle, historyItems, layoutKey, liveItem,
    rememberedReadingPosition, updateActiveNavigatorNode, updateVisibleNavigatorNodes, viewportEl, widthReady])

  useLayoutEffect(() => {
    if (!followHandle.isFollowing()) capturePageAnchor()
  }, [capturePageAnchor, followHandle])

  // New user messages force follow; committed answers keep an existing follow intent.
  useLayoutEffect(() => {
    const count = messages.length
    const previous = prevMessagesRef.current
    prevMessagesRef.current = { conversationId, count, lastId: messages[count - 1]?.id }
    // 切到另一个会话不是新消息：位置由上面的会话恢复决定。
    if (previous.conversationId !== conversationId) return

    if (count > previous.count && messages[count - 1]?.id !== previous.lastId) {
      const lastRole = messages[count - 1]?.role
      if (lastRole === 'user') cancelHistoryNavigation()
      if (lastRole === 'user' || (lastRole === 'assistant' && followHandle.isFollowing())) {
        followHandle.stickToBottom()
      }
    }
  }, [conversationId, messages, followHandle, cancelHistoryNavigation])

  // After the row ref measures the handoff, keep following while heavy content hydrates.
  const liveScrollHandoffRef = useRef({ conversationId, live: liveRowActive, frozen: streamFrozen })
  // WebKit can reset scrollTop when the live row leaves normal flow, before
  // layout effects run. Snapshot the detached reader before that DOM commit.
  const liveDisplayChanged = liveScrollHandoffRef.current.live
    && (!liveRowActive || liveScrollHandoffRef.current.frozen !== streamFrozen)
    && liveScrollHandoffRef.current.conversationId === conversationId
  const preserveHandoffReading = liveDisplayChanged && !followHandle.isFollowing() && viewportEl
  const handoffReadingOffset = preserveHandoffReading ? viewportEl.scrollTop : null
  const handoffReadingPosition = preserveHandoffReading ? captureLiveReadingPosition(viewportEl, layoutKey) : null
  const activeReadingPosition = liveDisplayChanged ? handoffReadingPosition
    : liveTransitionReading && liveTransitionReading.conversationId === conversationId
      ? liveTransitionReading.position
      : rememberedReadingPosition
  useLayoutEffect(() => {
    const previous = liveScrollHandoffRef.current
    liveScrollHandoffRef.current = { conversationId, live: liveRowActive, frozen: streamFrozen }
    // 切换会话不是本会话的流式交接。
    if (previous.conversationId !== conversationId) {
      setLiveTransitionReading(null)
      return
    }
    if (!previous.live) return
    if (liveRowActive && previous.frozen === streamFrozen) return
    setLiveTransitionReading({ conversationId, position: handoffReadingPosition })
    if (!streamFollowIntentRef.current && !followHandle.isFollowing()) {
      if (handoffReadingPosition && forceMountRenderIndexRef.current == null && !focusMessageId) {
        const index = liveRowActive ? null : historyItems.findIndex((item) => readingRowKey(item) === handoffReadingPosition.rowKey)
        if (index === null || index >= 0) {
          beginReadingRestore(handoffReadingPosition, index)
          return
        }
      }
      if (handoffReadingOffset !== null) followHandle.restoreReadingPosition(handoffReadingOffset)
      if (!liveRowActive) beginStreamSettleEagerHydrate()
      return
    }
    if (liveRowActive) return

    cancelNavigatorSettle()
    navigatorHoldRef.current = null
    navigatorFrozenScrollTopRef.current = null

    const generation = beginMessageNavigationHydrate()
    navigatorSettleGenerationRef.current = generation
    setNavigationLock(true)

    if (historyItems.length > 0) {
      setForceMountRenderIndex(historyItems.length - 1)
    }

    followHandle.markLayoutCompensation()
    followHandle.stickToBottom()
    bottomHoldRef.current = {
      generation,
      frames: 0,
      stable: 0,
      lastScrollHeight: -1,
    }
    setBottomHoldEpoch((value) => value + 1)
  }, [
    beginReadingRestore,
    cancelNavigatorSettle,
    conversationId,
    followHandle,
    focusMessageId,
    historyItems,
    handoffReadingOffset,
    handoffReadingPosition,
    liveRowActive,
    streamFrozen,
    setNavigationLock,
  ])

  // During generation minHeight reserves space below the latest user message.
  // On settle transfer the same reserve to the spacer before paint. Ordinary
  // conversation opens do not inherit this send-time whitespace.
  const reserveTurnRef = useRef<string | null>(null)
  const reserveConversationRef = useRef(conversationId)
  const applyReserveRef = useRef<(() => void) | null>(null)
  useLayoutEffect(() => {
    const wrap = tailWrapRef.current
    const spacer = tailSpacerRef.current
    if (!wrap || !spacer || !viewportEl) {
      applyReserveRef.current = null
      return
    }
    // 列表跨会话复用：上一会话留下的 minHeight 和跟随意图不属于这个会话，清掉但不贴底。
    const switched = reserveConversationRef.current !== conversationId
    reserveConversationRef.current = conversationId
    if (switched) {
      reserveTurnRef.current = null
      wrap.style.minHeight = ''
    }
    let lastUserId: string | null = null
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].role === 'user') {
        lastUserId = messages[i].id
        break
      }
    }
    // Whitespace belongs to the sent turn, not to the lifetime of this list.
    // Rewind/delete must never transfer it to an earlier question.
    if (streaming) reserveTurnRef.current = lastUserId
    else if (reserveTurnRef.current !== lastUserId) reserveTurnRef.current = null

    const apply = () => {
      const totalSize = virtualizer.getTotalSize()
      // Settling ref callbacks update virtualizer before React re-renders historySize.
      // Sync the history sizer box now so scrollHeight matches totalSize in this layout pass.
      const nextTotalHeight = `${totalSize}px`
      if (historySizerRef.current && historySizerRef.current.style.height !== nextTotalHeight) {
        historySizerRef.current.style.height = nextTotalHeight
      }
      const needAnchor = streaming || streamFrozen || Boolean(reserveTurnRef.current)
      let anchor: (typeof virtualizer.measurementsCache)[number] | undefined
      if (needAnchor && lastUserId) {
        const index = renderIndexByKey.get(lastUserId)
          ?? historyItems.findIndex((item) => item.kind === 'message' && item.message.id === lastUserId)
        anchor = index !== undefined && index >= 0 ? virtualizer.measurementsCache[index] : undefined
      }
      if (streaming || streamFrozen) {
        const reserve = sendReserveHeight(viewportEl.clientHeight, anchor?.size ?? 0, LIST_EDGE_PADDING_PX)
        const previousMinHeight = wrap.style.minHeight
        const nextMinHeight = `${Math.round(reserve)}px`
        if (previousMinHeight !== nextMinHeight) wrap.style.minHeight = nextMinHeight
        // 留白交还给 minHeight：不还的话上一轮量出来的高度会和 minHeight 叠成两段预留。
        const edgePx = `${LIST_EDGE_PADDING_PX}px`
        if (spacer.style.height !== edgePx) spacer.style.height = edgePx
        if (!previousMinHeight && nextMinHeight !== previousMinHeight && followHandle.isFollowing()) {
          followHandle.markLayoutCompensation()
          followHandle.pinIfFollowing()
        }
        return
      }
      const hadStreamingMinHeight = Boolean(wrap.style.minHeight)
      const previousSpacerHeight = spacer.style.height
      if (hadStreamingMinHeight) wrap.style.minHeight = ''
      if (!reserveTurnRef.current || !anchor) {
        const edgePx = `${LIST_EDGE_PADDING_PX}px`
        if (previousSpacerHeight !== edgePx) spacer.style.height = edgePx
      } else {
        const reserve = sendReserveHeight(viewportEl.clientHeight, anchor.size, LIST_EDGE_PADDING_PX)
        // 跨度用 spacer 自己的顶边量，与 spacer 当前高度无关，避免自反馈。
        const span = totalSize - anchor.end
          + spacer.getBoundingClientRect().top - wrap.getBoundingClientRect().top
        const nextSpacerHeight = `${Math.max(LIST_EDGE_PADDING_PX, Math.round(reserve - span))}px`
        if (previousSpacerHeight !== nextSpacerHeight) spacer.style.height = nextSpacerHeight
      }
      // minHeight → spacer transfer changes scrollHeight. Re-pin so we don't
      // freeze on the old (too large) bottom and leave a blank band under the answer.
      const settlingBottom = bottomHoldRef.current !== null && spacer.style.height !== previousSpacerHeight
      if ((hadStreamingMinHeight || settlingBottom) && (streamFollowIntentRef.current || followHandle.isFollowing())) {
        followHandle.markLayoutCompensation()
        if (hadStreamingMinHeight) followHandle.stickToBottom()
        else followHandle.pinIfFollowing()
      }
    }

    applyReserveRef.current = apply
    apply()
  }, [conversationId, streaming, streamFrozen, messages, historyItems, renderIndexByKey, viewportEl, reserveEpoch, followHandle, virtualizer, historySize])

  // 视口高度会变（ask_user 面板出现/消失、输入框长高、窗口 resize），仅在视口实例变化时绑定一次 RO。
  useLayoutEffect(() => {
    if (!viewportEl || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(() => applyReserveRef.current?.())
    observer.observe(viewportEl)
    return () => observer.disconnect()
  }, [viewportEl])

  // 墨墨状态行：生成中贴底跟随时固定在底部（sticky），正文从它上方滚上去，不再被一行行往下挤。
  // 离开底部、按住指针（跟随暂停）或生成结束时松开，贴着内容走。
  const pinStatusLine = useSyncExternalStore(
    followHandle.subscribePinning,
    () => streaming && !streamFrozen && followHandle.isPinningBottom(),
  )

  const renderItem = useCallback(
    (item: RenderItem) => {
      const readingAnchor = activeReadingPosition?.rowKey === readingRowKey(item) ? activeReadingPosition?.block : undefined
      switch (item.kind) {
        case 'spacer':
          return <div aria-hidden="true" style={{ height: item.size }} />
        case 'agent-handoff':
          return <AgentHandoffDivider handoff={item.handoff} pending={item.pending} lang={lang} />
        case 'fork-origin': {
          const label = lang === 'zh' ? '分叉自对话' : 'Forked from conversation'
          return <TimelineDivider label={label} action={onOpenConversation && {
            label: `${label} · ${item.title}`, open: () => onOpenConversation(item.sourceId),
          }}><GitFork size={13} aria-hidden="true" />{label} · {item.title}</TimelineDivider>
        }
        case 'interruption': {
          const label = 'Run interrupted'
          const message = item.message
          const detail = message.degraded?.reason || ((message.group_id ?? message.groupId) && message.model)
          return <TimelineDivider label={label}><CircleStop size={13} aria-hidden="true" />
            {label}{detail && <span>· {detail}</span>}
          </TimelineDivider>
        }
        case 'message': {
          const msg = item.message
          const assistantStats = msg.role === 'assistant'
            ? assistantStreamStatsByMessageId[msg.id]
            : undefined
          const bubble = (
            <MessageRowBubble
              message={msg}
              conversationId={conversationId}
              conversationArtifactsById={conversationArtifactsById}
              tokensPerSec={assistantStats?.tokensPerSec}
              estimatedWorkDurationMs={item.estimatedWorkDurationMs}
              reasoningDurationMs={assistantStats?.reasoningDurationMs}
              reasoningDurationMsBySegmentId={assistantStats?.reasoningDurationMsBySegmentId}
              sentModels={item.sentModels}
              turnWork={workByMessageId.get(msg.id)}
              autoWorkReply={autoWorkReplies.get(msg.id)}
              readingAnchor={readingAnchor}
              revealReasoning={reasoningReveal?.messageId === msg.id ? reasoningReveal.generation : undefined}
              isTrailingUserTurn={msg.role === 'user' && tail[tail.length - 1]?.id === msg.id}
              conversationStreaming={streaming || streamFrozen}
              onUpdateMessage={msg.role === 'assistant' ? onUpdateMessage : undefined}
              // 编辑/重生成入口在任何 run 在飞时都不可用（AC3）。streamFrozen 也算在飞：
              // 本地取消后 send invoke 尚未返回，此窗口内触发只会被 in-flight 兜底静默吞掉
              // （编辑文本会被无声丢弃），所以从入口处直接收起。
              onRegenerateMessage={streaming || streamFrozen ? undefined : onRegenerateMessage}
              onReplyWithModel={
                onReplyWithModel
                  && !streaming
                  && !streamFrozen
                  && lastAssistantTurn?.ids.has(msg.id)
                  ? onReplyWithModel
                  : undefined
              }
              replyOccupiedModels={
                lastAssistantTurn?.ids.has(msg.id) ? lastAssistantTurn.occupiedModels : undefined
              }
              onForkMessage={msg.optimistic ? undefined : onForkMessage}
              onRewindMessage={streaming || streamFrozen ? undefined : onRewindMessage}
              onDeleteMessage={onDeleteMessage}
              onSaveMessageToNote={onSaveMessageToNote}
              agentPlanOverride={msg.id === legacyPlanMessageId ? agentPlanState : null}
              onExecuteAgentPlan={msg.role === 'assistant' ? onExecuteAgentPlan : undefined}
              outlineEligible={msg.role === 'assistant' && !streamFrozen}
              onOutlineSourceChange={handleOutlineSourceChange}
            />
          )
          return msg.role === 'user' && msg.turn_model?.previous
            ? <><TurnModelDivider turn={msg.turn_model} lang={lang} />{bubble}</> : bubble
        }
        case 'group': {
          const selectedMessageId = groupSelections?.[item.groupId] ?? null
          return (
            <MessageGroup
              conversationId={conversationId}
              conversationArtifactsById={conversationArtifactsById}
              groupId={item.groupId}
              messages={item.messages}
              selectedMessageId={selectedMessageId}
              focusedMessageId={focusedGroupAnswer?.conversationId === conversationId
                && focusedGroupAnswer?.groupId === item.groupId ? focusedGroupAnswer.messageId : undefined}
              readingAnchor={readingAnchor}
              revealReasoning={reasoningReveal && item.messages.some(message => message.id === reasoningReveal.messageId)
                ? reasoningReveal : undefined}
              onSelectColumn={onSetGroupSelection || focusedGroupAnswer ? selectGroupAnswer : undefined}
              onUpdateMessage={onUpdateMessage}
              onRegenerateMessage={streaming || streamFrozen ? undefined : onRegenerateMessage}
              onReplyWithModel={
                onReplyWithModel
                  && !streaming
                  && !streamFrozen
                  && item.messages.some(message => isLastAssistantTurn(tail, message.id))
                  ? onReplyWithModel
                  : undefined
              }
              replyOccupiedModels={
                lastAssistantTurn?.ids.has(item.messages[0]?.id) ? lastAssistantTurn.occupiedModels : undefined
              }
              onForkMessage={onForkMessage}
              onDeleteMessage={streaming || streamFrozen ? undefined : onDeleteMessage}
              deleteLabel={messageDeleteLabel}
              onSaveMessageToNote={onSaveMessageToNote}
              outlineEligible={!streamFrozen}
              onOutlineSourceChange={handleOutlineSourceChange}
            />
          )
        }
        case 'live-group':
          return (
            <MessageGroup
              conversationId={conversationId}
              conversationArtifactsById={conversationArtifactsById}
              groupId={item.groupId}
              messages={[]}
              animateEntrance={animateLiveEntrance}
              readingAnchor={readingAnchor}
              onSaveMessageToNote={onSaveMessageToNote}
            />
          )
        case 'streaming':
          return (
            <MessageRowBubble
              live={item.live}
              animateEntrance={animateLiveEntrance}
              readingAnchor={readingAnchor}
              conversationId={conversationId}
              conversationArtifactsById={conversationArtifactsById}
              turnWork={liveTurnWork}
            />
          )
        case 'compaction-divider':
          return (
            <CompactionDivider
              boundary={item.boundary}
              lang={lang}
            />
          )
        case 'compaction-summary':
          return (
            <CompactionSummaryPanel
              boundary={item.boundary}
              lang={lang}
            />
          )
        case 'context-clear-divider':
          return (
            <ContextClearDivider
              boundary={item.boundary}
              lang={lang}
              animate={item.animate}
            />
          )
        case 'error': {
          const { degraded, retryMessageId } = item
          // A failed reply can leave a frozen preview. The run command, not
          // the preview state, guards against concurrent regeneration.
          return (
            <div className="chat-motion-fade-up flex w-full min-w-0 flex-col items-start gap-2 py-3">
              {degraded && <DegradedAnswerCard degraded={degraded} />}
              {retryMessageId && onRegenerateMessage && (
                <Button size="sm" onClick={() => void onRegenerateMessage(retryMessageId)}>
                  <RotateCcw size={13} strokeWidth={2} />
                  {i18n[lang].chatRetry}
                </Button>
              )}
            </div>
          )
        }
      }
    },
    [
      autoWorkReplies,
      conversationId,
      conversationArtifactsById,
      assistantStreamStatsByMessageId,
      agentPlanState,
      legacyPlanMessageId,
      onUpdateMessage,
      onRegenerateMessage,
      onReplyWithModel,
      onForkMessage,
      onRewindMessage,
      onDeleteMessage,
      messageDeleteLabel,
      onSaveMessageToNote,
      onExecuteAgentPlan,
      onOpenConversation,
      streaming,
      streamFrozen,
      lastAssistantTurn,
      tail,
      workByMessageId,
      liveTurnWork,
      animateLiveEntrance,
      groupSelections,
      focusedGroupAnswer,
      reasoningReveal,
      activeReadingPosition,
      onSetGroupSelection,
      selectGroupAnswer,
      handleOutlineSourceChange,
      lang,
    ],
  )

  // Historical rows stay absolutely positioned; live growth stays in normal
  // flow outside the virtualizer's measurements. Both use ONE keyed sibling
  // array and parent, so committing only changes position/props, never mounts
  // a replacement MessageBubble/MessageGroup. The spacer preserves the original
  // history + live + chrome geometry, including the send reserve.
  const visibleRows = virtualItems.flatMap((virtualItem) => {
    const item = itemAt(virtualItem.index)
    return item ? [{ item, virtualItem }] : []
  })
  const rows: Array<{ item: RenderItem; virtualItem?: (typeof virtualItems)[number] }> = visibleRows
  if (liveItem) rows.push({ item: liveItem })

  // Delivery events and queue receipts may render in either order. Match by identity,
  // not text, so repeated user messages remain distinct and acknowledgements never duplicate them.
  const deliveredInjectionIds = useMemo(() => {
    if (!pendingInjections?.length) return EMPTY_STRING_SET
    return new Set([
      ...liveEdges.injectionIds.split('\0').filter(Boolean),
      ...messages.flatMap(message => message.tool_calls ?? message.toolCalls ?? [])
        .flatMap(tool => [userSteerId(tool), userFollowUpId(tool)].filter(Boolean)),
    ])
  }, [liveEdges.injectionIds, messages, pendingInjections?.length])
  const visibleInjections = (pendingInjections ?? []).filter(message =>
    !deliveredInjectionIds.has(message.id))

  const renderTail = () => (
    <div ref={tailWrapRef}>
      {rows.map(({ item, virtualItem }) => (
        <div
          key={`${conversationId ?? 'empty'}:${item.key}`}
          ref={virtualItem
            ? (import.meta.env.MODE !== 'test' ? measureHistoryRow : undefined)
            : liveRowRef}
          data-index={virtualItem?.index}
          data-chat-item-key={virtualItem ? measurementKey(item) : undefined}
          data-chat-row-index={virtualItem?.index}
          data-chat-row-key={item.key}
          data-chat-reading-row={item.kind !== 'spacer' ? '' : undefined}
          data-chat-live-reading-row={virtualItem ? undefined : ''}
          data-chat-reading-key={virtualItem ? undefined : readingRowKey(item)}
          data-message-id={item.kind === 'message' ? item.message.id : item.kind === 'streaming' ? item.messageId : undefined}
          data-chat-message-list-item={item.kind}
          // `top`, not transform: layout positions snap to device pixels. A
          // translateY at 125% scaling lands text between pixels and smears it.
          className={virtualItem ? 'absolute left-0 w-full pb-0.5' : 'w-full pb-0.5'}
          style={virtualItem ? { top: virtualItem.start } : undefined}
        >
          {item.kind === 'group' || item.kind === 'live-group'
            ? renderItem(item)
            : <div className="chat-reading-content">{renderItem(item)}</div>}
        </div>
      ))}
      {compactionInProgress && (
        <div className="chat-reading-content pb-0.5" data-chat-message-list-item="compaction-progress">
          <CompactionInProgress lang={lang} />
        </div>
      )}
      {errorItem && (
        <div className="chat-reading-content pb-0.5" data-chat-message-list-item={errorItem.kind}>
          {renderItem(errorItem)}
        </div>
      )}
      {/* 墨墨、排队消息和尾部留白一起贴底固定：槽位就是完全滚到底时的位置，排队消息变高也不用另算。 */}
      <div
        className={pinStatusLine ? 'z-[1] bg-[var(--theme-surface)]' : undefined}
        style={pinStatusLine ? { position: 'sticky', bottom: TAIL_BOTTOM_PADDING_PX, boxShadow: `0 ${TAIL_BOTTOM_PADDING_PX}px 0 var(--theme-surface)` } : undefined}
      >
        {(messages.length > 0 || streaming || Boolean(botId)) && (
          <div className="chat-reading-content">
            <StreamStatusLine conversationId={conversationId} botId={botId} active={streaming && !streamFrozen && !liveGroup}
              backgroundWait={backgroundWait} lang={lang} />
          </div>
        )}
        <div className="chat-reading-content">
          <QueuedMessages messages={visibleInjections} conversationId={conversationId} lang={lang}
            canInsert={canInsertQueuedMessage} running={streaming} onInsert={onInsertQueuedMessage}
            onRemove={onRemoveQueuedMessage} onRestore={onRestoreQueuedMessage} />
        </div>
        <div ref={tailSpacerRef} aria-hidden="true" style={{ height: LIST_EDGE_PADDING_PX }} />
      </div>
    </div>
  )

  return (
    <div ref={listRootRef} data-chat-density={density} className={`chat-message-list chat-content-inset relative flex min-h-0 flex-1 flex-col ${navigatorTurnCount >= MESSAGE_NAVIGATOR_MIN_TURNS ? 'has-message-navigator' : ''}`}>
      <ConnectedChatHeadingOutline
        store={navOverlayStore}
        listRootRef={listRootRef}
        conversationId={conversationId}
        onNavigate={navigateToOutlineHeading}
      />
      {navigatorTurnCount >= MESSAGE_NAVIGATOR_MIN_TURNS && (
        <ConnectedMessageNavigator
          key={conversationId}
          store={navOverlayStore}
          nodes={navigatorNodes}
          onBrowse={openRail}
          onNavigate={navigateToNavigatorNode}
        />
      )}
      {historyLoadError && <ErrorNotice message={historyLoadError} />}
      <div
        ref={setScrollEl}
        onContextMenu={handleContextMenu}
        onClickCapture={handleDisclosureClick}
        onAnimationEndCapture={(event) => {
          if (event.animationName === 'kv-search-focus-flash' && event.target instanceof HTMLElement) {
            event.target.classList.remove('kv-search-focus-flash')
          }
        }}
        onScroll={handleNavigatorScroll}
        onScrollCapture={(event) => {
          if (event.target !== event.currentTarget) scheduleNavigatorSync()
        }}
        onMouseOverCapture={(event) => {
          if (event.target instanceof Element && event.target.closest('.chat-message-group-col')) scheduleNavigatorSync()
        }}
        // 不加进场动画：列表按会话 key 重建，每次切换都会重播，看起来就是「刷新了一下」。
        className={`chat-scroll-viewport custom-scrollbar flex-1 overflow-y-auto ${navigatorLockActive ? 'is-navigator-locking' : ''}`}


      >
        <ScrollFollowingContext.Provider value={followContext}>
        <OpenDelegatedConversation.Provider value={onOpenConversation}>
        <DelegationProjectionContext.Provider value={delegationProjection}>
        <BotDirectReceiptOwners.Provider value={botDirectReceiptOwners}>
        <BotDirectReplyTargets.Provider value={botDirectReplyTargets}>
        <BotWorkRequestTargets.Provider value={botWorkRequestTargets}>
        <div ref={setContentEl} data-chat-layout-key={layoutKey} className={`chat-message-list-inner mx-auto w-full px-6 ${hasWideGroups ? 'chat-message-list-inner--wide' : 'max-w-4xl'}`}>
          <div data-chat-rows-root className="relative w-full">
            <div ref={historySizerRef} aria-hidden="true" style={{ height: historySize }} />
            <div data-chat-message-list-item="tail" className="w-full" style={{ paddingBottom: TAIL_BOTTOM_PADDING_PX }}>
              {renderTail()}
            </div>
          </div>
        </div>
        </BotWorkRequestTargets.Provider>
        </BotDirectReplyTargets.Provider>
        </BotDirectReceiptOwners.Provider>
        </DelegationProjectionContext.Provider>
        </OpenDelegatedConversation.Provider>
        </ScrollFollowingContext.Provider>
      </div>
      {/* 上下边界渐变遮罩，纯覆盖层。颜色必须跟 .chat-main-pane 的底色走（--theme-surface）——
          别用 var(--bg)，那个只在 .kv / .settings-embedded 作用域里定义，在聊天区是未定义值，整条 linear-gradient
          会静默失效（表现就是「加了没效果」）。不走 mask-image：那会让整个滚动容器每帧走遮罩合成，长列表上白给。 */}
      <div aria-hidden="true" className="pointer-events-none absolute inset-x-0 top-0 z-[1] h-6 bg-gradient-to-b from-[var(--theme-surface)] to-transparent" />
      <div aria-hidden="true" className="pointer-events-none absolute inset-x-0 bottom-0 z-[1] h-8 bg-gradient-to-t from-[var(--theme-surface)] to-transparent" />
      {jumpButton.present && (
        <button
          type="button"
          onClick={handleJumpToBottom}
          aria-label={i18n[lang].chatJumpToBottom}
          title={i18n[lang].chatJumpToBottom}
          tabIndex={jumpButton.closing ? -1 : undefined}
          className={`${jumpButton.closing ? 'chat-motion-pop-out pointer-events-none' : 'chat-motion-pop'} absolute bottom-4 left-1/2 z-10 flex h-9 w-9 -translate-x-1/2 items-center justify-center rounded-full border border-[var(--border-input)] bg-[var(--bg-input)] text-neutral-600 shadow-md transition-transform duration-[var(--kv-dur-instant)] ease-[var(--kv-ease-spring)] hover:text-neutral-900 active:scale-90`}
        >
          <ChevronDown size={18} strokeWidth={2} />
        </button>
      )}
      {msgMenu && (
        <MessageContextMenu
          anchor={msgMenu.anchor}
          hasSelection={msgMenu.selectionText.length > 0}
          canCopyMessage={msgMenu.messageText != null}
          onCopySelection={() => void copyToClipboard(msgMenu.selectionText)}
          onCopyMessage={() => msgMenu.messageText && void copyToClipboard(msgMenu.messageText)}
          onClose={closeMsgMenu}
        />
      )}
      <AddSelectionToChat containerEl={viewportEl} lang={lang} />
    </div>
  )
}

// memo：列表本身订阅 streamingStore，父级 Chat 重渲（非流式 state 变化）时不跟着白渲。
export const MessageList = memo(function MessageList(props: MessageListProps) {
  return (
    <ExternalSubagentRuntimeContext.Provider value={props.externalAgentId}>
      <MessagePromptSenderContext.Provider value={props.onSendPrompt}>
        <MessageListBase {...props} />
      </MessagePromptSenderContext.Provider>
    </ExternalSubagentRuntimeContext.Provider>
  )
})
