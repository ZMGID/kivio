import { ExtensionCenter, catalog, initializeExtensions, extensionIdForPath, useExtensions, useExtensionPath } from '../extensions/public/host'
import { PluginCenterHeading } from './market/PluginCenterHeading'
import { lazy, memo, Profiler, Suspense, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ProfilerOnRenderCallback, type ReactNode, type Ref } from 'react'
import { flushSync } from 'react-dom'
import { SettingsNavFooter, type ConversationSelectionScope, type ExtensionsNavItem } from './Sidebar'
import { ChatSidebarPane } from './ChatSidebarPane'
import { marketUsePrompt } from './market/marketModel'
import type { MarketPlugin } from '../api/market'
import { getChatSettingsRoute } from './chatSettingsRoute'
import { useChatRouting } from './hooks/useChatRouting'
import { useSettingsExit } from './hooks/useSettingsExit'
import { useSidebarLayout } from './hooks/useSidebarLayout'
import { useConversationRunMarks } from './hooks/useConversationRunMarks'
import { useAssistantActions } from './hooks/useAssistantActions'
import { createChatNavigationController } from './chatNavigationController'
import { createConversationWarmCache } from './conversationWarmCache'
import { EMPTY_HISTORY_DIRECTORY, isPartialConversation, mergeConversationMetadata } from './conversationHistoryWindow'
import { keepNewerTodoState, patchTodoState } from './agentTodoState'
import { keepNewerContextMeasurement } from './contextPanel'
import { keepNewerConversationTitle, patchConversationTitle } from './conversationTitle'
import { forgetChatReadingPosition, readingWindowAnchor } from './chatReadingPosition'
import { useTurnModelUpdates } from './hooks/useTurnModelUpdates'
import { createChatExecutionOwner } from './chatExecutionOwner'
import { createChatStreamLifecycleOwner, type StreamLifecycleResult } from './chatStreamLifecycleOwner'
import { createChatPopoutOwnershipOwner } from './chatPopoutOwnershipOwner'
import { createRunInteractionInbox } from './runInteractionInbox'
import { createChatSendController, type SendPresentationEvent } from './chatSendController'
import { BotDirectHistoryProvider, BotDirectHistoryTitlebar } from './bots/BotDirectHistory'
import { createChatRunCommands, type RunCommandPresentationEvent } from './chatRunCommands'
import { createStreamPreviewOwner } from './streamPreviewOwner'
import { useExternalSendQueue } from './hooks/useExternalSendQueue'
import { useMessageQueue } from './hooks/useMessageQueue'
import type { QueuedMessage } from './hooks/useMessageQueue'
import { useComposerDraft } from './hooks/useComposerDraft'
import { useTauriEvent } from './hooks/useTauriEvent'
import {
  getRouteConversationId,
  getScheduleRoute,
  hashPath,
  isChatAssistantCenterPath,
  isChatKnowledgeCenterPath,
  isChatNotesPath,
  isChatReadingPath,
  isChatMediaPath,
  isChatOnboardingRoute,
  isChatAutomationsPath,
  isChatSchedulesPath,
  conversationHash,
  extensionsNavItemForView,
  setHash,
} from './chatRoutes'
import { AsyncQuestionsContext } from './asyncQuestionsContext'
import { ChatTitlebar } from './ChatTitlebar'
import { WindowControls } from './WindowControls'
import { usePanelShiftMotion } from './usePanelShiftMotion'
import { deriveToolStatusHint, findUnavailableRecommendedTools } from './toolAvailability'
import { useChatToolIndicator } from './hooks/useChatToolIndicator'
import { useConversationContext, useRefreshContextOnSettingsChange } from './hooks/useConversationContext'
import { useConversationMetaMutations } from './hooks/useConversationMetaMutations'
import { useMessageActions } from './hooks/useMessageActions'
import { ChatTitlebarActions } from './ChatTitlebarActions'
import { ModelSelector } from './ModelSelector'
import { ConversationTitlebarControls } from './ConversationTitlebarControls'
import { PeerThreadViewerDrawer } from './PeerThreadViewerDrawer'
import { openPeerThreadViewer, parsePeerDelegatedThreadId } from './peerThreadViewerStore'
import { ThreadHandoffModal } from './ThreadHandoffModal'
import {
  captureConversationNavigation,
  completeConversationTransition,
  invalidateConversationTransition,
  isCurrentConversationNavigation,
} from './conversationTransitionStore'
import type { AssistantStreamStats, MessageListProps } from './MessageList'
import type { InputBarProps } from './InputBar'
import { deriveDshPresetModes, derivePermissionModes, useDetectedExternalAgents, useDshCustomPresets } from './permissionModes'
import { ContextIndicator } from './ContextIndicator'
import {
  agentRuntimesEqual,
  BUILTIN_AGENT_RUNTIME,
  chatApi,
  normalizeAgentRuntime,
} from './api'
import { loadLastAgentRuntime } from './lastAgentRuntime'
import { isRemoteWebSession } from '../api/remoteBridge'
import { loadLastModel, resolvePreferredChatModel } from '../data/chatModelPreference'
import {
  loadLastThinkingLevel,
  loadLastWebSearchMode,
  persistLastChatModelToSettings,
} from './composerPreferences'
import {
  resolveSendSkillId,
  normalizeSkill,
  skillRecommendedTools,
  skillsForExpert,
} from './skillSelection'
import {
  conversationLastMessageContent,
  optimisticConversationListItem,
  patchOptimisticConversationTitle,
  pruneSettledOptimisticItems,
  settleOptimisticConversationListItems,
} from './optimisticSidebar'
import { additionalDirectoriesOf, isPlainBlankConversation } from './conversationFields'
import { isEmptyChatPresentation } from './emptyHero'
import {
  chatTitlebarMacInsetClass,
  chatTitlebarRowClass,
  isMac,
  usesNativeTitlebar,
} from './platform'
import type {
  ChatProject,
  ChatSet,
  Conversation,
  ConversationListItem,
  ConversationSearchHit,
  AgentPlanMode,
  AgentPlanState,
  AgentTodoState,
  GoalState,
  PendingAttachment,
  SkillMeta,
  ModelRef,
  WebSearchMode,
} from './types'
import {
  api,
  builtinWebSearchSupported,
  resolveProviderWebSearchMode,
  type ChatHookPayload,
} from '../api/tauri'
import { getSettingsCached, subscribeSettings, updateSettingsCached } from '../api/settingsCache'
import { knownChatConversationRevision, recordChatConversationRevision, setExclusiveConversationIds } from '../api/chatProtocol'
import { notifyError, publishNotice } from '../components/appNoticeStore'
import type { SettingsShellHandle, SettingsTab } from '../settings/public/shell'
import { UpdateCard } from '../settings/public/updates'
import { useChatUpdateExperience } from './hooks/useChatUpdateExperience'
import { ReleaseHighlightsModal } from './releaseHighlights/ReleaseHighlightsModal'
import { AppDialogHost } from '../components/AppDialog'
import { confirmDialog } from '../components/dialogQueue'
import { i18n, LangContext, type Lang } from '../components/i18n'
import { estimateTokens } from '../utils/tokens'
import {
  forgetRememberedChatRoute,
} from './persistence'
import { RightDock } from './dock/RightDock'
import { useRightDock } from './hooks/useRightDock'
import { insertTextIntoComposer } from './composerInsert'
import { draftKey, updateComposerDraft, type BotDirectReplyQuote } from './composerDraft'
import { ChatDockTabContext, requestDockMarkdownPreview, requestDockSideAsk } from './dock/dockPreview'
import { isTauriRuntime } from './utils'
import { onChatImageViewerOpen, type ChatImageViewerItem } from './imageViewer'
import {
  getCoarse as getStreamCoarse,
  setCoarse as setStreamCoarse,
  useStreamCoarse,
} from './streamingStore'
import {
  resetGroups,
} from './groupStreamingStore'
import { onChatPerfProfiler, useChatPerfLongTaskProbe, useChatPerfRenderProbe } from './chatPerformanceProbe'
import { ChatRouteKeepAlive } from './ChatRouteKeepAlive'
import { ChatConversationPane } from './ChatConversationPane'
import { VoiceCallContext, useVoiceCall } from './voice/useVoiceCall'
import { GoalCard } from './GoalCard'
import { composerGoal, useGoalDraft } from './goalPresentation'
import { PopoutOccupiedPlaceholder } from './popout/PopoutOccupiedPlaceholder'
import { emptyPopoutConversation, stripConversationMessages } from './popout/conversationStub'
import {
  findSubagentToolIndex,
  isStreamTerminal,
  mergeSubagentProgress,
  messageToolCalls,
} from './streamApply'
import { isPlanApproval } from './toolApproval'
import { PendingInteractionSlot } from './PendingInteractionSlot'
import { botDirectMessageRef, isBotSyntheticUserMessage } from '../api/botContracts'

const AssistantCenter = lazy(() => import('./AssistantCenter').then((module) => ({
  default: module.AssistantCenter,
})))

const OnboardingShell = lazy(() => import('../onboarding/public/shell').then((module) => ({
  default: module.OnboardingShell,
})))

const MediaStation = lazy(() => import('./MediaStation').then((module) => ({
  default: module.MediaStation,
})))

const MarketPage = lazy(() => import('./market/MarketPage').then((module) => ({
  default: module.MarketPage,
})))

const VoiceStage = lazy(() => import('./voice/VoiceStage').then((module) => ({
  default: module.VoiceStage,
})))

const SettingsShell = lazy(() => import('../settings/public/shell').then((module) => ({
  default: module.SettingsShell,
})))
const SessionCenter = lazy(() => import('./public/sessionCenter').then((module) => ({
  default: module.SessionCenter,
})))
const ChatMarkdown = lazy(() => import('./public/markdown').then((module) => ({
  default: module.ChatMarkdown,
})))

const SkillCenter = lazy(() => import('./SkillCenter').then((module) => ({
  default: module.SkillCenter,
})))

const McpCenter = lazy(() => import('./McpCenter').then((module) => ({
  default: module.McpCenter,
})))

const KnowledgeCenter = lazy(() => import('./KnowledgeCenter').then((module) => ({
  default: module.KnowledgeCenter,
})))

const NotesCenter = lazy(() => import('./NotesCenter').then((module) => ({
  default: module.NotesCenter,
})))

const TasksCenter = lazy(() => import('./scheduledTasks/TasksCenter').then((module) => ({
  default: module.TasksCenter,
})))

type ChatView = import('./routeCodec').ChatView

interface ChatProps {
  onSettingsChange: () => void
  /**
   * 首屏内容就绪回调（一次性）。宿主（App）据此把窗口 show 从“App 挂载即弹出”推迟到
   * “Chat 首屏可渲染”，避免窗口弹出后仍在转圈。初始视图为设置页时，就绪信号来自
   * SettingsShell 的 onReady；其余视图挂载后即视为骨架就绪。
   */
  onContentReady?: () => void
}

/** 设置区的独立渲染边界。侧栏折叠、聊天流式状态变化不应重新执行设置页大树。 */
const ChatSettingsPane = memo(function ChatSettingsPane({
  settingsRef,
  className,
  initialTab,
  onTabChange,
  reserveTrafficLightSpace,
  onClose,
  onSettingsChange,
  onReady,
  renderSessionCenter,
  renderPluginCenter,
  lang,
  onOpenSettings,
  onSelectLang,
  onOpenUsage,
  onOpenReleaseHighlights,
  resolveReleaseHighlightsLabel,
  onRender,
}: {
  settingsRef: Ref<SettingsShellHandle>
  className: string
  initialTab: SettingsTab
  onTabChange: (tab: SettingsTab) => void
  reserveTrafficLightSpace: boolean
  onClose: () => void
  onSettingsChange: () => void
  onReady: () => void
  renderSessionCenter: (lang: Lang) => ReactNode
  renderPluginCenter: (lang: Lang) => ReactNode
  lang: Lang
  onOpenSettings: (tab?: 'about') => void
  onSelectLang: (lang: Lang) => void
  onOpenUsage: () => void
  onOpenReleaseHighlights: (appVersion: string) => void
  resolveReleaseHighlightsLabel: (appVersion: string, lang: Lang) => string | undefined
  onRender: ProfilerOnRenderCallback
}) {
  // 首次懒加载期间先挂好同构双栏外壳，保证半透明模式下左栏 scrim 与右栏阅读底色零闪白。
  const fallback = (
    <div className={className}>
      <div
        className={`settings-embedded kv flex min-h-0 min-w-0 flex-1${
          reserveTrafficLightSpace ? ' settings-embedded--traffic-safe' : ''
        }`}
      >
        <aside className="settings-embedded-nav" />
        <main className="kv-content settings-embedded-main" />
      </div>
    </div>
  )
  return (
    <Suspense fallback={fallback}>
      <div className={className}>
        <Profiler id="SettingsShell" onRender={onRender}>
          <SettingsShell
            ref={settingsRef}
            variant="embedded"
            initialTab={initialTab}
            onTabChange={onTabChange}
            reserveTrafficLightSpace={reserveTrafficLightSpace}
            onClose={onClose}
            onSettingsChange={onSettingsChange}
            onReady={onReady}
            renderSessionCenter={renderSessionCenter}
            renderPluginCenter={renderPluginCenter}
            navFooter={<SettingsNavFooter lang={lang} onOpenSettings={onOpenSettings} onSelectLang={onSelectLang} onOpenUsage={onOpenUsage} />}
            renderReleaseNotes={(markdown) => (
              <Suspense fallback={<p>{markdown}</p>}>
                <ChatMarkdown content={markdown} />
              </Suspense>
            )}
            onOpenReleaseHighlights={onOpenReleaseHighlights}
            resolveReleaseHighlightsLabel={resolveReleaseHighlightsLabel}
          />
        </Profiler>
      </div>
    </Suspense>
  )
})

// 设置当前视图的流式错误（写 streamingStore 的 coarse 片）。模块级函数，调用点无需进
// useCallback 依赖。注意：与 setStreamErrorForConversation 不同，这里只改当前视图、不写
// streamErrorsRef（保持原 setStreamError(useState) 的语义）。
function setStreamError(error: string): void {
  setStreamCoarse({ streamError: error })
}

type SendMessageOptions = {
  embedded?: boolean
  planMessageId?: string
  botDirectReplyTo?: string
  forceNewConversation?: boolean
  conversationOverride?: Conversation | null
  /** 外部队列可记录已创建/已 patch 的会话，失败重试继续该会话。 */
  onPartialConversation?: (conversation: Conversation) => void
  /** 前置校验完成、消息正式进入本地发送流程；输入框可立即清空。 */
  onAccepted?: () => void
  /** 显式指定本次发送的 Skill（插件市场“使用”）；不传则沿用当前会话的 Skill。 */
  skillId?: string | null
}

/** 稳定空数组：没有排队消息时不要每次渲染都造一个新引用。 */
const NO_QUEUED_MESSAGES: QueuedMessage[] = []

export default function Chat({ onSettingsChange, onContentReady }: ChatProps) {
  useChatPerfRenderProbe('Chat', { view: hashPath() })
  useChatPerfLongTaskProbe()
  const extensions = useExtensions()
  const [dockToolbarHost, setDockToolbarHost] = useState<HTMLDivElement | null>(null)
  const [imageViewerToolbarHost, setImageViewerToolbarHost] = useState<HTMLDivElement | null>(null)
  const [automationToolbarHost, setAutomationToolbarHost] = useState<HTMLDivElement | null>(null)
  const extensionId = extensionIdForPath(useExtensionPath())
  useEffect(() => { void initializeExtensions().catch(() => {}) }, [])
  const [chatView, setChatView] = useState<ChatView>(() => {
    const path = hashPath()
    if (isChatOnboardingRoute(path)) return 'onboarding'
    if (getChatSettingsRoute(window.location.hash)) return 'settings'
    if (isChatAssistantCenterPath(path)) return 'assistants'
    if (isChatKnowledgeCenterPath(path)) return 'knowledge'
    if (isChatReadingPath(path) || path.startsWith('chat/extensions/')) return 'extensions'
    if (isChatNotesPath(path)) return 'notes'
    if (isChatMediaPath(path)) return 'media'
    if (isChatAutomationsPath(path)) return 'automations'
    if (isChatSchedulesPath(path)) return 'schedules'
    return 'conversation'
  })
  const tasksLeaveGuardRef = useRef<(() => Promise<boolean>) | null>(null)
  const registerTasksLeaveGuard = useCallback((guard: (() => Promise<boolean>) | null) => {
    tasksLeaveGuardRef.current = guard
  }, [])
  const requestTasksLeave = useCallback(async () => {
    return await tasksLeaveGuardRef.current?.() ?? true
  }, [])
  // 首屏就绪只发一次。初始视图是设置页则等 SettingsShell.onReady；否则挂载后即发。
  const contentReadyEmittedRef = useRef(false)
  const emitContentReady = useCallback(() => {
    if (contentReadyEmittedRef.current) return
    contentReadyEmittedRef.current = true
    onContentReady?.()
  }, [onContentReady])
  const initialViewIsSettingsRef = useRef(chatView === 'settings')
  useLayoutEffect(() => {
    // 初始设置页把就绪信号委托给 SettingsShell.onReady（数据就绪才可渲染）；
    // 其余初始视图（会话/助手/技能/引导）挂载即有骨架，直接发信号。
    if (!initialViewIsSettingsRef.current) emitContentReady()
  }, [emitContentReady])
  const [currentConversation, setCurrentConversation] = useState<Conversation | null>(null)
  const [historyLoadError, setHistoryLoadError] = useState<{ conversationId: string; message: string } | null>(null)
  const [warmConversationCache] = useState(() => createConversationWarmCache(chatApi.getConversationWindow))
  const [resumingId, setResumingId] = useState<string | null>(null)
  const resumingIdRef = useRef<string | null>(null)
  const resuming = currentConversation !== null && currentConversation.id === resumingId
  useEffect(() => () => warmConversationCache.clear(), [warmConversationCache])
  const [conversationRenderRequestId, setConversationRenderRequestId] = useState(0)
  /** 全局搜索跳转目标；MessageList 完成滚动后清空。 */
  const [messageFocus, setMessageFocus] = useState<{ messageId: string; reasoning?: boolean } | null>(null)
  const {
    collapsed: sidebarCollapsed,
    width: sidebarWidth,
    setCollapsed: setSidebarCollapsedPersisted,
    collapse: handleCollapseSidebar,
    setWidth: handleSidebarWidthChange,
    isMobileViewport,
    closeMobileDrawer,
  } = useSidebarLayout()
  const [searchOpen, setSearchOpen] = useState(false)
  const createProjectRef = useRef<() => void>(null)
  const [selectedProject, setSelectedProject] = useState<ChatProject | null>(null)
  const [selectedSet, setSelectedSet] = useState<ChatSet | null>(null)
  // 流式高频状态已移到 streamingStore（useSyncExternalStore）。Chat 只订阅 coarse 这一片
  // （streaming/streamFrozen/cancelling/streamError，边沿才变），用于 showEmptyHero / drain 判定；
  // 内容快照由 MessageList 直接订阅，避免每帧 token 拖着整个 Chat 重渲。
  const streamCoarse = useStreamCoarse()
  /** 会话执行身份与乐观用户消息跨导航存活；高频正文仍在专用展示 store。 */
  const executionOwner = useRef(createChatExecutionOwner()).current
  useTurnModelUpdates(executionOwner, setCurrentConversation)
  const [previewOwner] = useState(createStreamPreviewOwner)
  const [streamLifecycleOwner] = useState(() => createChatStreamLifecycleOwner(executionOwner, previewOwner))
  const [interactionInbox] = useState(() => createRunInteractionInbox({
    confirmTool: api.chatConfirmToolCall,
    respondConsent: api.chatRespondSessionConsent,
  }))
  const interactionSnapshot = useSyncExternalStore(
    interactionInbox.subscribe,
    interactionInbox.getSnapshot,
    interactionInbox.getSnapshot,
  )
  useSyncExternalStore(
    executionOwner.subscribe,
    executionOwner.getRevision,
  )
  const [assistantStreamStatsByMessageId, setAssistantStreamStatsByMessageId] =
    useState<Record<string, AssistantStreamStats>>({})
  const [sidebarRefreshKey, setSidebarRefreshKey] = useState(0)
  const [workspaceRefreshKey, setWorkspaceRefreshKey] = useState(0)
  const [optimisticSidebarConversations, setOptimisticSidebarConversations] =
    useState<ConversationListItem[]>([])
  const [generatingConversationIds, setGeneratingConversationIds] = useState<ReadonlySet<string>>(
    () => new Set(),
  )
  const [popoutOwner] = useState(createChatPopoutOwnershipOwner)
  const popoutConversationIds = useSyncExternalStore(popoutOwner.subscribe, popoutOwner.membership)
  const conversationOccupied = Boolean(currentConversation?.id && popoutConversationIds.has(currentConversation.id))
  const {
    marks: conversationRunMarks,
    recordOutcome: recordRunOutcome,
    clearMark: clearRunMark,
    markConversationRead,
  } = useConversationRunMarks(
    chatView === 'conversation' && !conversationOccupied ? currentConversation?.id : undefined,
  )
  const [popoutNotice, setPopoutNotice] = useState<string | null>(null)
  useEffect(() => { setExclusiveConversationIds(popoutConversationIds) }, [popoutConversationIds])
  const [sidebarProfileRefreshKey, setSidebarProfileRefreshKey] = useState(0)
  // 欢迎页的输入上下文由一个 owner 管理；首次发送时统一落到新会话。
  const {
    value: {
      providerId: draftProviderId,
      model: draftModel,
      knowledgeBaseIds: draftKnowledgeBaseIds,
      forceKnowledgeSearch: draftForceKnowledgeSearch,
      additionalDirectories: draftAdditionalDirectories,
      thinkingLevel: draftThinkingLevel,
      webSearchMode: draftWebSearchMode,
      replyModels: draftReplyModels,
      agentRuntime: draftAgentRuntime,
      worktree: draftWorktree,
    },
    setProviderId: setDraftProviderId,
    setModel: setDraftModel,
    resetConversationContext: resetComposerDraftContext,
    setters: composerDraftSetters,
  } = useComposerDraft({
    providerId: '',
    model: '',
    thinkingLevel: loadLastThinkingLevel(),
    agentRuntime: loadLastAgentRuntime() ?? BUILTIN_AGENT_RUNTIME,
  })
  const [skills, setSkills] = useState<SkillMeta[]>([])
  const [uiLang, setUiLang] = useState<Lang>('zh')
  // 给只建一次的 controller 回调读当前语言用，免得把 uiLang 塞进它们的依赖而重建。
  const uiLangRef = useRef(uiLang)
  uiLangRef.current = uiLang
  // 工具目录 / MCP 开关 / 审批策略 / 供应商能力表（apiFormat 用于判断内置搜索能不能选）。
  const {
    enabledTools,
    mcpServers,
    webSearchEnabled,
    providerApiFormats,
    providerOAuthTypes,
    providerBaseUrls,
    enabledToolCount,
    toolDiscoveryPending,
    toolsDisabledReason,
    toolsRequested,
    approvalPolicy,
    disabledSkillIds,
    refresh: refreshToolIndicator,
    setApprovalPolicy: handleApprovalPolicyChange,
    toggleMcpServer: handleToggleMcpServer,
  } = useChatToolIndicator({ onSettingsChange })
  // Hook 执行失败：非阻断警告条。ponytail: 只留最新一条 —— Hook 是旁路观测，
  // 堆一个可滚动的失败列表没有对应的用户动作。
  const [hookWarning, setHookWarning] = useState<ChatHookPayload | null>(null)
  const [protocolVersionMismatch, setProtocolVersionMismatch] = useState(false)
  const [imageViewer, setImageViewer] = useState<{ item: ChatImageViewerItem; conversationId: string | null } | null>(null)
  const activeImageViewerItem =
    chatView === 'conversation'
    && !conversationOccupied
    && imageViewer
    && imageViewer.conversationId === (currentConversation?.id ?? null)
      ? imageViewer.item
      : null
  // 导入的对话：CLI 那边是否已经有新内容（ADR-0002）。只提示，不同步。
  const [importedHistoryStale, setImportedHistoryStale] = useState(false)
  const currentConversationIdRef = useRef<string | null>(null)
  // 始终指向最新 currentConversation。消息操作 handler（编辑/删除/重发）借此读取最新会话，
  // 而无需把 currentConversation 列进 useCallback 依赖——否则每次切模型/思考等级（currentConversation
  // 换引用）这些 handler 都换身份，打穿 MessageBubble 的 memo 导致全列表重渲（公式 remount 闪烁）。
  const currentConversationRef = useRef(currentConversation)
  currentConversationRef.current = currentConversation

  const refreshSidebar = useCallback(() => {
    setSidebarRefreshKey((key) => key + 1)
  }, [])

  useTauriEvent(api.onChatConversationsChanged, refreshSidebar, [refreshSidebar])

  const {
    contextState,
    contextLoading,
    contextError,
    resetContext,
    compactingConversationIds,
    markConversationCompacting,
    animateClearBoundaryId,
    refreshContextStats,
    refreshCurrent: handleRefreshContext,
    compressConversation,
    clearCurrent: handleClearContext,
  } = useConversationContext({ currentConversation, currentConversationIdRef, setCurrentConversation, refreshSidebar })
  const contextCompressing = currentConversation
    ? compactingConversationIds.has(currentConversation.id)
    : false

  useEffect(() => {
    const id = currentConversation?.id
    if (!id) {
      setImportedHistoryStale(false)
      return
    }
    let cancelled = false
    void chatApi
      .importedHistoryStale(id)
      .then((stale) => {
        if (!cancelled) setImportedHistoryStale(stale)
      })
      // 检查不了就当没过期——这只是个提示，不该因为它报错打断打开对话。
      .catch(() => {
        if (!cancelled) setImportedHistoryStale(false)
      })
    return () => {
      cancelled = true
    }
  }, [currentConversation?.id])
  const streamErrorsRef = useRef<Record<string, string>>({})
  const settingsRef = useRef<SettingsShellHandle>(null)
  // A 合帧（render coalescing）：高频 stream/tool/subagent/userprompt 事件不再每条都同步
  // setState 重渲，而是把"待显示的快照"记到 ref，用 requestAnimationFrame 每帧最多 flush 一次。

  useEffect(() => onChatImageViewerOpen((item) => {
    setImageViewer({ item, conversationId: currentConversationRef.current?.id ?? null })
  }), [])

  useEffect(() => {
    const activeId = currentConversation?.id ?? null
    setImageViewer((current) => {
      if (!current) return null
      if (chatView !== 'conversation' || conversationOccupied || current.conversationId !== activeId) return null
      return current
    })
  }, [chatView, conversationOccupied, currentConversation?.id])

  const generatingConversationIdsRef = useRef<Set<string>>(new Set())
  const syncGeneratingConversationIds = useCallback(() => {
    const next = new Set([
      ...executionOwner.activeConversationIds(),
      ...previewOwner.streamingConversationIds(),
      ...interactionInbox.getSnapshot().pendingToolConversationIds,
    ])
    const previous = generatingConversationIdsRef.current
    if (previous.size === next.size && [...previous].every((id) => next.has(id))) return
    generatingConversationIdsRef.current = next
    setGeneratingConversationIds(next)
  }, [executionOwner, interactionInbox, previewOwner])

  useEffect(() => interactionInbox.subscribe(syncGeneratingConversationIds), [interactionInbox, syncGeneratingConversationIds])

  // These hooks retain the latest callbacks internally, so their commands can be
  // used by earlier lifecycle handlers without a second Chat-level ref bridge.
  const messageQueue = useMessageQueue({
    onCompactContext: (conversation) => compressConversation(conversation.id),
    onSendMessage: async (content, attachments, { conversationOverride, botDirectReplyTo }) => {
      const result = await sendController.send({ content, attachments, queuedConversation: conversationOverride, botDirectReplyTo })
      return result.composerAccepted
    },
    onRestoreToComposer: (message) => {
      insertTextIntoComposer(message.content, message.attachments)
      if (message.botDirectReply && currentConversationIdRef.current) {
        updateComposerDraft(draftKey(currentConversationIdRef.current), draft => ({ ...draft, botDirectReply: message.botDirectReply }))
      }
    },
    onPendingChange: (conversationId, pending) => {
      void chatApi.setGoalUserQueuePending(conversationId, pending)
    },
  })
  const queueCommands = messageQueue.commands
  const handleStopCompression = useCallback(() => {
    const id = currentConversationIdRef.current
    if (id) void chatApi.cancelStream(id).catch((err) => console.error('Failed to stop compaction:', err))
  }, [])
  const handleCompressContext = useCallback(async () => {
    const conversation = currentConversationRef.current
    if (!conversation || compactingConversationIds.has(conversation.id)) return
    queueCommands.enqueueCompact(conversation.id)
    if (!executionOwner.snapshot(conversation.id).inFlight && !previewOwner.isStreaming(conversation.id)) {
      await queueCommands.drain(conversation)
    }
  }, [compactingConversationIds, executionOwner, previewOwner, queueCommands])

  const { drainExternalSends, wakeAfterRun } = useExternalSendQueue({
    onEnterConversationView: () => {
      if (!tasksLeaveGuardRef.current) {
        setChatView('conversation')
        return true
      }
      return requestTasksLeave().then((allowed) => {
        if (allowed) setChatView('conversation')
        return allowed
      })
    },
    onImportConversation: (messages, attachmentPaths) =>
      importExternalConversation(messages, attachmentPaths),
    onSendMessage: (content, attachments, options) =>
      handleSendMessage(content, attachments, options),
    onError: setStreamError,
  })

  // B：彻底把一个会话从所有本地乐观/in-flight/快照状态中剔除（ghost 清理）。
  // 不触碰 currentConversation/route，由调用方按场景决定。
  const dropConversationLocally = useCallback((conversationId: string) => {
    warmConversationCache.forget(conversationId)
    forgetChatReadingPosition(conversationId)
    delete streamErrorsRef.current[conversationId]
    interactionInbox.observe({ kind: 'drop', conversationId })
    previewOwner.drop(conversationId)
    executionOwner.observe({ kind: 'drop', conversationId })
    // 排队消息也一起剔除：会话没了，队列里那几条再没有能落到的地方（`drain` 也拿不到会话对象）。
    queueCommands.clearConversation(conversationId)
    setOptimisticSidebarConversations((items) => items.filter((item) => item.id !== conversationId))
    syncGeneratingConversationIds()
  }, [executionOwner, interactionInbox, previewOwner, queueCommands, syncGeneratingConversationIds, warmConversationCache])

  const setStreamErrorForConversation = useCallback((conversationId: string, error: string) => {
    if (error) {
      streamErrorsRef.current[conversationId] = error
    } else {
      delete streamErrorsRef.current[conversationId]
    }
    if (currentConversationIdRef.current === conversationId) {
      setStreamCoarse({ streamError: error })
    }
  }, [])

  const isCurrentConversationBusy = useCallback(() => (
    Boolean(currentConversationIdRef.current && (
      executionOwner.snapshot(currentConversationIdRef.current).inFlight
      || previewOwner.isStreaming(currentConversationIdRef.current)
      || compactingConversationIds.has(currentConversationIdRef.current)
    ))
  ), [executionOwner, previewOwner, compactingConversationIds])

  const applyConversation = useCallback((conversation: Conversation | null, replacingRetained = false) => {
    const current = currentConversationRef.current
    if (
      conversation
      && current
      && conversation.id === current.id
      && !replacingRetained
      && conversation.revision < current.revision
    ) {
      return
    }
    // 兜底网：后端已在所有返回 Conversation 的命令出口剥离 model_messages/api_messages
    // （strip_transcripts_for_frontend），所以正常路径到这里已是轻量副本。这里再剥一次，确保
    // 任何遗漏/未来新增的后端出口都不会把这两份前端永不读的转录留进 React state。后端回放读盘
    // 上完整副本，不受影响。
    if (conversation?.messages) {
      for (const m of conversation.messages) {
        if (m.role !== 'assistant') continue
        m.model_messages = undefined
        m.modelMessages = undefined
        m.api_messages = undefined
        m.apiMessages = undefined
      }
    }
    setCurrentConversation((previous) => {
      if (replacingRetained && conversation && previous && conversation.revision <= previous.revision
        && previous.history_source !== conversation.history_source) return conversation
      if (conversation && previous?.id === conversation.id
        && (conversation.revision < previous.revision || (conversation.revision === previous.revision
          && isPartialConversation(conversation) && !isPartialConversation(previous)))) return previous
      return conversation && keepNewerConversationTitle(
        keepNewerContextMeasurement(keepNewerTodoState(conversation, previous), previous),
        previous,
      )
    })
  }, [])


  const loadInputHistory = useCallback(async () => {
    const current = currentConversationRef.current
    if (!current) return null
    const lease = captureConversationNavigation()
    try {
      const complete = await chatApi.getConversation(current.id)
      if (!isCurrentConversationNavigation(lease) || currentConversationIdRef.current !== current.id) return null
      return complete.messages
        .filter(message => message.role === 'user' && !isBotSyntheticUserMessage(message.content)
          && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
        .map(message => message.content)
    } catch (error) {
      if (isCurrentConversationNavigation(lease) && currentConversationIdRef.current === current.id) {
        setStreamErrorForConversation(current.id, '读取输入历史失败，请重试。')
      }
      console.error('Failed to load input history:', error)
      return null
    }
  }, [setStreamErrorForConversation])

  const readingAnchor = useCallback((id: string) =>
    readingWindowAnchor(id, previewOwner.summary(id)?.messageId), [previewOwner])
  const readDisplayWindow = useCallback((id: string) =>
    chatApi.getConversationWindow(id, readingAnchor(id), { markViewed: true }), [readingAnchor])

  const rememberDisplayedConversation = useCallback(() => {
    const leaving = currentConversationRef.current
    if (!leaving || leaving.id === resumingIdRef.current || popoutOwner.owns(leaving.id)) return
    const { id } = leaving
    const epoch = executionOwner.turnEpoch(id)
    warmConversationCache.remember(leaving, readingAnchor(id), executionOwner.snapshot(id).inFlight
      ? () => executionOwner.snapshot(id).inFlight && executionOwner.turnEpoch(id) === epoch
      : undefined)
  }, [executionOwner, popoutOwner, readingAnchor, warmConversationCache])

  const occupyConversationInMain = useCallback((
    conversationId: string,
    source?: Conversation | ConversationListItem | null,
  ) => {
    if (currentConversationRef.current?.id !== conversationId) rememberDisplayedConversation()
    invalidateConversationTransition()
    resumingIdRef.current = null
    setResumingId(null)
    currentConversationIdRef.current = conversationId
    const current = currentConversationRef.current
    const next = current?.id === conversationId
      ? stripConversationMessages(current)
      : emptyPopoutConversation(conversationId, source ?? (current?.id === conversationId ? current : null))
    applyConversation(next)
    previewOwner.drop(conversationId)
    if (getStreamCoarse().streaming) {
      setStreamCoarse({ streaming: false, streamFrozen: false, cancelling: false })
    }
    setHash(conversationHash(conversationId))
  }, [applyConversation, previewOwner, rememberDisplayedConversation])

  /** 后台异步结果只能更新它发起时所属的会话，不能把用户后来打开的会话顶掉。 */
  const applyConversationIfCurrent = useCallback((expectedId: string, conversation: Conversation) => {
    if (currentConversationIdRef.current !== expectedId) return false
    applyConversation(conversation)
    return true
  }, [applyConversation])

  // 纯元数据更新（模型 / 思考等级 / 知识库挂载等）：合并后端返回的新元数据，但**保留现有
  // messages 数组引用**。否则每条消息都变成新对象，击穿 MessageBubble/ChatMarkdown 的 memo，
  // 历史消息里的 LaTeX 会整屏重渲闪一下。这类更新后端不会改 messages，沿用旧引用安全。
  const applyConversationMeta = useCallback((updated: Conversation) => {
    setCurrentConversation((prev) => {
      if (!prev || prev.id !== updated.id || updated.revision < prev.revision) return prev
      return mergeConversationMetadata(prev, updated)
    })
  }, [])

  const patchAgentTodoState = useCallback((nextState: AgentTodoState, revision?: number) => {
    setCurrentConversation((prev) => prev ? patchTodoState(prev, nextState, revision) : prev)
  }, [])

  const patchAgentPlanState = useCallback((nextState: AgentPlanState) => {
    setCurrentConversation((prev) => prev
      ? { ...prev, agent_plan_state: nextState, agentPlanState: nextState }
      : prev)
  }, [])

  const patchGoalState = useCallback((nextState: GoalState | null) => {
    setCurrentConversation((prev) => prev
      ? { ...prev, goal_state: nextState ?? undefined, goalState: nextState ?? undefined }
      : prev)
  }, [])

  const freezeStreamSnapshot = useCallback((conversationId: string): boolean => {
    const frozen = previewOwner.freeze(conversationId)
    syncGeneratingConversationIds()
    return frozen
  }, [previewOwner, syncGeneratingConversationIds])

  /** Freeze the visible preview until the committed conversation contains its answer.
   * The external store can flush before the conversation's React state update.
   */
  const settleStreamingPreview = useCallback((conversationId: string) => {
    previewOwner.complete(conversationId, {
      kind: 'persisted',
      committedMessages: currentConversationRef.current?.messages ?? [],
    })
  }, [previewOwner])

  const restoreStreamingPreview = useCallback((conversationId: string | null) => {
    previewOwner.activate(conversationId)
    interactionInbox.activate(conversationId)
    if (!conversationId) {
      setStreamCoarse({ streamError: '' })
      return
    }
    setStreamCoarse({ streamError: streamErrorsRef.current[conversationId] ?? '' })
  }, [interactionInbox, previewOwner])

  // One view reset for every navigation path that actually leaves a conversation.
  // Background execution remains owned by executionOwner and is not cancelled here.
  const clearDisplayedConversation = useCallback(() => {
    resumingIdRef.current = null
    setResumingId(null)
    currentConversationIdRef.current = null
    setImageViewer(null)
    applyConversation(null)
    restoreStreamingPreview(null)
  }, [applyConversation, restoreStreamingPreview])

  useEffect(() => {
    previewOwner.attach()
    return () => {
      previewOwner.dispose()
      resetGroups()
    }
  }, [previewOwner])

  const clearStreamSnapshot = useCallback((conversationId: string | null) => {
    if (!conversationId) return
    interactionInbox.observe({ kind: 'drop', conversationId })
    previewOwner.drop(conversationId)
    syncGeneratingConversationIds()
  }, [interactionInbox, previewOwner, syncGeneratingConversationIds])

  const activeAgentRuntime = useMemo(
    () => (currentConversation ? normalizeAgentRuntime(currentConversation) : draftAgentRuntime),
    [currentConversation, draftAgentRuntime],
  )
  const usesExternalRuntime = activeAgentRuntime.kind === 'external' && !!activeAgentRuntime.externalAgentId
  const usesChatRuntime = activeAgentRuntime.kind === 'chat'
  const {
    savingSelection,
    changeModel: handleModelChange,
    changeThinkingLevel: handleThinkingLevelChange,
    setWebSearchMode: handleSetWebSearchMode,
    changeReplyModels: handleChangeReplyModels,
    changeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    changeAdditionalDirectories: handleChangeAdditionalDirectories,
    toggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    changeRuntime: handleRuntimeChange,
    changeExternalModel: handleExternalModelChange,
    changeExternalSandbox: handleExternalSandboxChange,
    changeExternalPreset: handleExternalPresetChange,
    persistApprovedExternalSandbox,
    editGoal: handleEditGoal,
    pauseGoal: handlePauseGoal,
    resumeGoal: handleResumeGoal,
    cancelGoal: handleCancelGoal,
  } = useConversationMetaMutations({
    currentConversationRef,
    activeAgentRuntime,
    draft: composerDraftSetters,
    draftForceKnowledgeSearch,
    applyConversationMeta,
    applyConversationIfCurrent,
    setStreamErrorForConversation,
  })
  // 底栏模式胶囊：内置 Agent = Act/Goal/Plan；Kivio Chat 无此胶囊；本地 CLI = 沙盒档位。
  // CLI 没有档位时返回空表 → 胶囊隐藏。
  const detectedExternalAgents = useDetectedExternalAgents(currentConversation?.id ?? null)
  const activeExternalAgent = detectedExternalAgents.find((agent) => agent.id === activeAgentRuntime.externalAgentId)
  const activeAgentPlanMode = currentConversation?.agent_plan_state?.mode
    ?? currentConversation?.agentPlanState?.mode
    ?? 'act'
  const currentGoal = currentConversation?.goal_state ?? currentConversation?.goalState
  const visibleGoal = composerGoal(currentGoal, currentConversation?.messages ?? [])
  const goalActive = !!currentGoal && !['completed', 'cancelled'].includes(currentGoal.status)
  const goalDraft = useGoalDraft(currentConversation?.id)
  const composerModes = useMemo(
    () => derivePermissionModes({
      target: 'composer',
      agentRuntime: activeAgentRuntime,
      agents: detectedExternalAgents,
    }),
    [activeAgentRuntime, detectedExternalAgents],
  )
  const dshCustomPresets = useDshCustomPresets(activeAgentRuntime)
  const composerPresets = useMemo(
    () => deriveDshPresetModes(activeAgentRuntime, dshCustomPresets),
    [activeAgentRuntime, dshCustomPresets],
  )
  const currentConversationIsBlank = isPlainBlankConversation(currentConversation)
  const activeProviderId = currentConversation && !currentConversationIsBlank
    ? currentConversation.provider_id
    : draftProviderId
  const activeModel = currentConversation && !currentConversationIsBlank
    ? currentConversation.model
    : draftModel
  // 会话级三态联网搜索（任务 07-23）：会话显式模式优先 → 记住的全局默认（上次选择）
  // → 全局 nativeTools.webSearch 开关。这样选一次内置即成为所有新对话的默认。
  const requestedWebSearchMode = useMemo<WebSearchMode>(() => {
    if (currentConversation && !currentConversationIsBlank) {
      const explicit = currentConversation.webSearchMode ?? currentConversation.web_search_mode
      if (explicit) return explicit
    } else if (draftWebSearchMode) {
      return draftWebSearchMode
    }
    const remembered = loadLastWebSearchMode()
    if (remembered) return remembered
    return webSearchEnabled ? 'third_party' : 'off'
  }, [currentConversation, currentConversationIsBlank, draftWebSearchMode, webSearchEnabled])
  const activeWebSearchMode = resolveProviderWebSearchMode(requestedWebSearchMode, providerOAuthTypes[activeProviderId ?? ''])
  const activeBuiltinWebSearchSupported = useMemo(
    () => builtinWebSearchSupported(
      providerApiFormats[activeProviderId ?? ''],
      providerBaseUrls[activeProviderId ?? ''],
      providerOAuthTypes[activeProviderId ?? ''],
    ),
    [providerApiFormats, providerBaseUrls, providerOAuthTypes, activeProviderId],
  )
  // 多模型一问多答（任务 06-30）：当前生效的多答模型集（会话级持久 reply_models，欢迎页用草稿）。
  const activeReplyModels = useMemo<ModelRef[]>(
    () => (currentConversation && !currentConversationIsBlank
      ? currentConversation.reply_models ?? currentConversation.replyModels ?? []
      : draftReplyModels),
    [currentConversation, currentConversationIsBlank, draftReplyModels],
  )
  const storedActiveSkillId = currentConversation
    ? currentConversation.active_skill_id ?? currentConversation.activeSkillId ?? null
    : null
  const conversationProject = useMemo<{ id: string; name: string } | null>(() => {
    const id = currentConversation?.project_id ?? currentConversation?.projectId ?? null
    if (!id) return null
    return { id, name: currentConversation?.folder ?? '' }
  }, [currentConversation?.project_id, currentConversation?.projectId, currentConversation?.folder])
  const currentAssistantSnapshot =
    currentConversation?.assistant_snapshot ?? currentConversation?.assistantSnapshot ?? null
  const availableSkills = useMemo(
    () => skills.filter((skill) => !disabledSkillIds.includes(skill.id)),
    [disabledSkillIds, skills],
  )
  const enabledSkills = useMemo(() => skillsForExpert(availableSkills, currentAssistantSnapshot), [availableSkills, currentAssistantSnapshot])
  const slashSkills = useMemo(
    () => enabledSkills.map((skill) => ({
      id: skill.id,
      name: skill.name,
      description: skill.description,
      argumentHint: skill.argumentHint ?? skill.argument_hint ?? undefined,
      disableModelInvocation: skill.disableModelInvocation ?? skill.disable_model_invocation,
    })),
    [enabledSkills],
  )
  const effectiveSkillId = useMemo(() => {
    if (
      storedActiveSkillId
      && enabledSkills.some((skill) => skill.id === storedActiveSkillId)
    ) {
      return storedActiveSkillId
    }
    return null
  }, [enabledSkills, storedActiveSkillId])
  const effectiveSkill = useMemo(
    () => enabledSkills.find((skill) => skill.id === effectiveSkillId) ?? null,
    [effectiveSkillId, enabledSkills],
  )
  const effectiveSkillRecommendedTools = useMemo(
    () => skillRecommendedTools(effectiveSkill),
    [effectiveSkill],
  )


  const currentAssistantId =
    currentConversation?.assistant_id
    ?? currentConversation?.assistantId
    ?? currentAssistantSnapshot?.id
    ?? null

  const toolStatusHint = useMemo(() => deriveToolStatusHint({
    toolsDisabledReason,
    enabledToolCount,
    toolsRequested,
    effectiveSkillId,
    recommendedTools: effectiveSkillRecommendedTools,
    unavailableRecommendedTools: findUnavailableRecommendedTools(
      effectiveSkillRecommendedTools, enabledTools, toolDiscoveryPending,
    ),
  }), [
    effectiveSkillId, effectiveSkillRecommendedTools, enabledToolCount, enabledTools,
    toolDiscoveryPending, toolsDisabledReason, toolsRequested,
  ])

  const sendDisabledReason = effectiveSkillRecommendedTools.length > 0 ? toolStatusHint : ''

  // Navigation owns the route/load/popout commit lease. The page supplies only
  // its display effects and the Tauri read adapter; no hook is wired back via ref.
  const navigation = useMemo(() => createChatNavigationController({
    currentConversation: () => currentConversationRef.current,
    currentConversationId: () => currentConversationIdRef.current,
    knownConversationRevision: knownChatConversationRevision,
    isResumingConversation: id => resumingIdRef.current === id,
    listPopouts: popoutOwner.list,
    readConversation: readDisplayWindow,
    readConversationWindow: async (conversationId, preview, anchorMessageId) => {
      if (anchorMessageId) return chatApi.getConversationWindow(conversationId, anchorMessageId, { markViewed: true })
      const lease = captureConversationNavigation()
      const cached = await warmConversationCache.get(conversationId, chatApi.syncConversation, preview)
      if (!isCurrentConversationNavigation(lease)) throw new Error('Conversation selection changed')
      if (cached) {
        if (cached.revision >= knownChatConversationRevision(conversationId)) return cached
        warmConversationCache.forget(conversationId)
      }
      return readDisplayWindow(conversationId)
    },
    readHistoryPage: chatApi.getConversationPage,
    showHistoryPage: applyConversation,
    isConversationInFlight: (conversationId) => executionOwner.snapshot(conversationId).inFlight,
    prepareNewConversation: () => {
      rememberDisplayedConversation()
      setSelectedProject(null)
      setSelectedSet(null)
      setAssistantStreamStatsByMessageId({})
      resetComposerDraftContext()
      clearDisplayedConversation()
      resetContext()
    },
    clearEmptyChat: () => {
      setAssistantStreamStatsByMessageId({})
      setStreamError('')
    },
    requestClearChat: async (conversationId) => {
      const busy = () => executionOwner.snapshot(conversationId).inFlight || previewOwner.isStreaming(conversationId)
      if (busy()) return 'busy'
      const t = i18n[uiLangRef.current]
      const confirmed = await confirmDialog({ message: t.chatClearChatConfirm, confirmLabel: t.dialogClear, danger: true })
      if (!confirmed) return 'cancelled'
      // 对话框不冻结页面：等待期间可能已开始新一轮回复。
      return busy() ? 'busy' : 'confirmed'
    },
    deleteConversation: async (conversationId) => { await chatApi.deleteConversation(conversationId) },
    cancelDeletedRun: async (conversationId) => { await chatApi.cancelStream(conversationId) },
    finalizeDeletedChat: (conversationId, clearCurrentView) => {
      dropConversationLocally(conversationId)
      clearRunMark(conversationId)
      if (clearCurrentView) {
        setAssistantStreamStatsByMessageId({})
        resetContext()
        clearDisplayedConversation()
      }
      refreshSidebar()
    },
    reportClearError: setStreamErrorForConversation,
    showHistoryTarget: (conversation, messageId) => {
      applyConversation(conversation)
      setMessageFocus({ messageId })
    },
    reportHistoryError: (conversationId, message) => {
      setHistoryLoadError(message ? { conversationId, message } : null)
    },
    reportConversationChanged: () => {
      notifyError(uiLangRef.current === 'zh'
        ? '对话仍在更新，请重新打开。'
        : 'The conversation is still updating. Open it again to retry.')
    },
    focusPopout: (conversationId) => { void chatApi.focusConversationPopout(conversationId) },
    occupyPopout: (conversationId) => occupyConversationInMain(conversationId, currentConversationRef.current),
    prepareSelection: (focusMessageId, fresh, focusReasoning) => {
      setImageViewer(null)
      if (fresh) {
        setAssistantStreamStatsByMessageId({})
        setHookWarning(null)
      }
      setMessageFocus(focusMessageId ? { messageId: focusMessageId, reasoning: focusReasoning } : null)
    },
    showConversation: (conversation, { renderRequestId, selection, focusMessageId, focusReasoning, retained }) => {
      if (currentConversationRef.current?.id !== conversation.id) rememberDisplayedConversation()
      const replacingRetained = !retained && resumingIdRef.current === conversation.id
      if (replacingRetained && currentConversationRef.current?.title !== conversation.title) refreshSidebar()
      if (!retained) warmConversationCache.forget(conversation.id)
      resumingIdRef.current = retained ? conversation.id : null
      // The external preview store and React history must commit to the same conversation.
      flushSync(() => {
        setResumingId(resumingIdRef.current)
        currentConversationIdRef.current = conversation.id
        applyConversation(conversation, replacingRetained)
        if (renderRequestId > 0) setConversationRenderRequestId(renderRequestId)
        restoreStreamingPreview(conversation.id)
        if (selection) {
          markConversationRead(conversation.id)
          setMessageFocus(focusMessageId ? { messageId: focusMessageId, reasoning: focusReasoning } : null)
        }
        else setStreamCoarse({ cancelling: false })
      })
    },
    resetConversation: () => {
      rememberDisplayedConversation()
      clearDisplayedConversation()
    },
    discardConversation: (conversationId, error, selection) => {
      console.error('Failed to load conversation:', error)
      dropConversationLocally(conversationId)
      if (
        currentConversationIdRef.current === conversationId
        || (!selection && currentConversationIdRef.current === null)
      ) {
        clearDisplayedConversation()
      }
      refreshSidebar()
      setStreamError(error.message)
    },
  }), [
    applyConversation, clearDisplayedConversation, clearRunMark,
    dropConversationLocally, executionOwner, markConversationRead, occupyConversationInMain, popoutOwner,
    previewOwner, readDisplayWindow, rememberDisplayedConversation, refreshSidebar, resetComposerDraftContext, resetContext, restoreStreamingPreview,
    setStreamErrorForConversation, warmConversationCache,
  ])

  const {
    settingsRoute,
    openSettingsRoute,
    openPluginsSettings,
    syncConversationRoute,
    syncOnboardingRoute,
    openEmbeddedSettings,
    openChatSettings: handleOpenChatSettings,
    openAssistantCenter,
    openSkillCenter,
    openExtensionsItem,
  } = useChatRouting({
    onViewChange: setChatView,
    onLoadConversation: navigation.loadRouteConversation,
    onResetConversation: navigation.resetRouteConversation,
    onLeaveConversation: navigation.leaveConversation,
    currentConversationIdRef,
    tasksLeaveGuardRef,
    requestTasksLeave,
  })
  const pluginSection = 'section' in settingsRoute ? settingsRoute.section : 'plugins'
  const selectedPluginId = 'pluginId' in settingsRoute ? settingsRoute.pluginId : null
  const selectPlugin = useCallback((pluginId: string | null) => openSettingsRoute({ tab: 'plugins', pluginId }), [openSettingsRoute])
  const extensionsActive = chatView === 'extensions' && extensionId && extensions.enabled.includes(extensionId) ? `extension:${extensionId}` as const : extensionsNavItemForView(chatView)

  const updateExperience = useChatUpdateExperience({
    chatView,
    onOpenSettingsTab: openEmbeddedSettings,
  })

  const handleOnboardingExit = useCallback(() => {
    updateExperience.markOnboardingFinished()
    setChatView('conversation')
    syncConversationRoute(null)
  }, [syncConversationRoute, updateExperience])

  const reloadConversation = navigation.reloadConversation
  const handleSelectConversation = navigation.selectConversation

  const loadDefaultModel = useCallback(async () => {
    try {
      const settings = await getSettingsCached()
      setUiLang((settings.settingsLanguage as Lang) || 'zh')
      const last = loadLastModel()
      const preferred = resolvePreferredChatModel({
        providers: settings.providers || [],
        last,
        storedChat: settings.defaultModels?.chat ?? { providerId: '', model: '' },
        legacyChat: {
          providerId: settings.chatProviderId || '',
          model: settings.chatModel || '',
        },
        lens: {
          providerId: settings.lens?.providerId || '',
          model: settings.lens?.model || '',
        },
        translator: {
          providerId: settings.translatorProviderId || '',
          model: settings.translatorModel || '',
        },
      })
      setDraftProviderId(preferred.providerId)
      setDraftModel(preferred.model)
      // 聊天里选过的模型才写回 settings，避免把 Lens/翻译回落误当成 Chat 默认。
      const stored = settings.defaultModels?.chat
      if (
        last
        && last.providerId === preferred.providerId
        && last.model === preferred.model
        && (stored?.providerId !== last.providerId || stored?.model !== last.model)
      ) {
        void persistLastChatModelToSettings(last.providerId, last.model)
      }
    } catch {
      setDraftProviderId('dev-provider')
      setDraftModel('dev-model')
    }
  }, [setDraftModel, setDraftProviderId])

  const skillProjectCwdRef = useRef('')
  const skillLoadEpochRef = useRef(0)
  const loadSkills = useCallback(async (reload = false) => {
    const epoch = ++skillLoadEpochRef.current
    const id = currentConversationIdRef.current
    if (!isTauriRuntime()) { setSkills([]); return }
    try {
      const result = id
        ? await api.chatSessionSkills(id, reload)
        : await api.chatSkillsList(undefined, skillProjectCwdRef.current || undefined)
      if (epoch !== skillLoadEpochRef.current || id !== currentConversationIdRef.current) return
      if (!result.success) throw new Error(result.error || i18n[uiLang].chatSkillListLoadFailed)
      setSkills(result.skills.map(normalizeSkill))
    } catch (err) {
      if (reload) throw err
      if (epoch === skillLoadEpochRef.current && id === currentConversationIdRef.current) setSkills([])
      console.error('Failed to load chat skills:', err)
    }
  }, [currentConversationIdRef, uiLang])
  const handleReloadSkills = useCallback(() => loadSkills(true), [loadSkills])

  useEffect(() => {
    void loadDefaultModel()
  }, [loadDefaultModel])

  useEffect(() => {
    return subscribeSettings((next) => {
      setUiLang((next.settingsLanguage as Lang) || 'zh')
    })
  }, [])

  const onReturnedToConversation = useCallback(() => {
    void loadSkills()
    void refreshToolIndicator()
  }, [loadSkills, refreshToolIndicator])

  const {
    releaseSettings,
    closeSettings: handleSettingsClose,
    runAfterLeavingSettings,
  } = useSettingsExit({
    chatView,
    setChatView,
    settingsRef,
    currentConversationIdRef,
    syncConversationRoute,
    onReturnedToConversation,
  })

  const runAfterLeavingEditors = useCallback((
    action: () => void,
    options?: { restoreCurrentRoute?: boolean },
  ) => {
    if (!tasksLeaveGuardRef.current) {
      runAfterLeavingSettings(action, options)
      return
    }
    void requestTasksLeave().then((allowed) => {
      if (allowed) runAfterLeavingSettings(action, options)
    })
  }, [requestTasksLeave, runAfterLeavingSettings])

  const handleSettingsChange = useCallback(() => {
    onSettingsChange()
    void loadDefaultModel()
    void loadSkills()
    void refreshToolIndicator()
    setSidebarProfileRefreshKey((key) => key + 1)
    setSidebarRefreshKey((key) => key + 1)
  }, [loadDefaultModel, loadSkills, onSettingsChange, refreshToolIndicator])

  useEffect(() => {
    void popoutOwner.list().catch((err) => console.error('Failed to list conversation popouts:', err))
  }, [popoutOwner])

  useTauriEvent(api.onConversationPopoutsChanged, (payload) => {
    const change = popoutOwner.changed(payload.conversationIds)
    setExclusiveConversationIds(change.next)
    void navigation.reconcilePopouts(change.previous, change.next)
  }, [navigation, popoutOwner])

  useEffect(() => {
    if (!popoutNotice) return
    const timer = window.setTimeout(() => setPopoutNotice(null), 4000)
    return () => window.clearTimeout(timer)
  }, [popoutNotice])

  const finishStreamingRun = useCallback(
    async (payload: { reason?: string; conversationId?: string; runId?: string | null; turnEpoch?: number }) => {
      const conversationId = payload.conversationId ?? currentConversationIdRef.current
      if (!conversationId) return
      const terminalEpoch = payload.turnEpoch ?? executionOwner.turnEpoch(conversationId)
      const canCommit = () => executionOwner.turnEpoch(conversationId) === terminalEpoch
      const navigationLease = captureConversationNavigation()
      const canPresent = () => canCommit() && isCurrentConversationNavigation(navigationLease)
      if (!canCommit()) return
      interactionInbox.observe(payload.runId
        ? { kind: 'runTerminal', conversationId, runId: payload.runId }
        : { kind: 'drop', conversationId })
      const preservedPartial = payload.reason === 'error' ? freezeStreamSnapshot(conversationId) : false
      // 兜底：run 结束时压缩必然已终止；防御后端遗漏终止事件把"压缩中"状态卡死。
      markConversationCompacting(conversationId, false)
      if (payload.reason === 'error') {
        setStreamErrorForConversation(
          conversationId,
          streamErrorsRef.current[conversationId] || i18n[uiLangRef.current].chatReplyFailedRetry,
        )
      }
      if (currentConversationIdRef.current === conversationId) {
        try {
          await reloadConversation(conversationId, { force: true, canCommit: canPresent })
        } catch (error) {
          if (canPresent() && currentConversationIdRef.current === conversationId) {
            const message = error instanceof Error ? error.message : String(error)
            setStreamErrorForConversation(conversationId, `回复已结束，但会话回载失败；重新打开此会话重试：${message}`)
          }
        }
      }
      if (!canCommit()) return
      refreshSidebar()
      // The invoke owner already retired this local run before invoking the
      // terminal port. A new run may have started during the read, so never
      // retire execution again by bare conversation ID.
      if (!preservedPartial) settleStreamingPreview(conversationId)
      syncGeneratingConversationIds()
    },
    [executionOwner, freezeStreamSnapshot, interactionInbox, markConversationCompacting, refreshSidebar, reloadConversation, setStreamErrorForConversation, settleStreamingPreview, syncGeneratingConversationIds],
  )

  const finishExternalStreamingRun = useCallback((ready: Extract<StreamLifecycleResult, { kind: 'ready' }>) => {
    const { conversationId, reason } = ready.terminal
    const navigationLease = captureConversationNavigation()
    const canPresent = () => isCurrentConversationNavigation(navigationLease)
      && currentConversationIdRef.current === conversationId
      && !popoutOwner.owns(conversationId)
    void streamLifecycleOwner.settleExternalTerminal(
      ready.permit,
      // Reading is side-effect-free. A stale terminal must not call the
      // navigation helper, which applies its result before the run permit is
      // checked again.
      () => queueCommands.hasQueued(conversationId)
        ? chatApi.getConversation(conversationId)
        : canPresent() ? readDisplayWindow(conversationId) : Promise.resolve(null),
      (outcome) => {
        if (reason) recordRunOutcome(conversationId, reason)
        const conversation = outcome.kind === 'loaded' ? outcome.value : null
        const loadError = outcome.kind === 'failed' ? outcome.error : null
        if (conversation && canPresent()) {
          applyConversation(conversation)
        }
        markConversationCompacting(conversationId, false)
        const preservePartial = reason === 'error' || Boolean(loadError)
        if (preservePartial) {
          if (!freezeStreamSnapshot(conversationId)) clearStreamSnapshot(conversationId)
        } else {
          // Same settle contract as the built-in path: judge "has the twin landed"
          // against the messages React has *committed* (`currentConversationRef`),
          // never against the list `applyConversation` just handed to setState.
          // The freshly loaded list always contains the twin, so passing it made
          // `complete` clear the live bubble synchronously (SyncLane) one frame
          // before the DefaultLane conversation update painted the twin — the
          // "live unmounted, twin not yet there" blank frame at run end.
          settleStreamingPreview(conversationId)
        }
        if (loadError && canPresent()) {
          setStreamErrorForConversation(
            conversationId,
            `回复已结束，但会话回载失败；重新打开此会话重试：${loadError.message}`,
          )
        } else if (reason === 'error' && canPresent()) {
          setStreamErrorForConversation(
            conversationId,
            streamErrorsRef.current[conversationId] || i18n[uiLangRef.current].chatReplyFailedRetry,
          )
        }
        refreshSidebar()
        syncGeneratingConversationIds()
        void queueCommands.settleAfterRun(conversationId, reason === 'error' ? null : conversation)
        void wakeAfterRun()
      },
    )
  }, [
    applyConversation, clearStreamSnapshot, freezeStreamSnapshot, markConversationCompacting,
    popoutOwner, queueCommands, readDisplayWindow, recordRunOutcome, refreshSidebar, setStreamErrorForConversation, settleStreamingPreview,
    streamLifecycleOwner, syncGeneratingConversationIds, wakeAfterRun,
  ])

  // React 的权威消息提交后才清 live 预览；定时兜底和旧轮失效归 previewOwner。
  useEffect(() => {
    if (currentConversation) previewOwner.reconcile(currentConversation.id, currentConversation.messages)
  }, [currentConversation, previewOwner])

  const finishStreamingRunWithConversation = useCallback((
    conversationId: string,
    conversation: Conversation,
  ) => {
    recordChatConversationRevision(conversationId, conversation.revision)
    if (currentConversationIdRef.current === conversationId) {
      applyConversation(conversation)
    }
    interactionInbox.observe({ kind: 'drop', conversationId })
    settleStreamingPreview(conversationId)
    syncGeneratingConversationIds()
  }, [applyConversation, interactionInbox, settleStreamingPreview, syncGeneratingConversationIds])

  const settlementPorts = useMemo<Parameters<ReturnType<typeof createChatExecutionOwner>['finish']>[2]>(() => ({
      recordOutcome: recordRunOutcome,
      completeWithConversation: finishStreamingRunWithConversation,
      completeTerminal: finishStreamingRun,
      abandonPreview: (id) => {
        if (!freezeStreamSnapshot(id)) clearStreamSnapshot(id)
      },
      settleQueue: (id, conversation) => {
        const delivery = queueCommands.settleAfterRun(id, conversation)
        void wakeAfterRun()
        return delivery
      },
    }), [clearStreamSnapshot, finishStreamingRun, finishStreamingRunWithConversation, freezeStreamSnapshot, queueCommands, recordRunOutcome, wakeAfterRun])

  useTauriEvent(api.onPeerReview, kind => {
    const zh = uiLangRef.current === 'zh'
    publishNotice({
      id: 'peer-review',
      tone: 'info',
      message: kind === 'link' ? (zh ? '有设备连接请求待处理' : 'A device connection needs your approval')
        : (zh ? '有跨设备任务待审阅' : 'A task from a linked device needs your review'),
      actionLabel: zh ? '连接设置' : 'Connection settings',
      onAction: handleOpenChatSettings,
    })
  }, [handleOpenChatSettings])
  useTauriEvent(api.onChatProtocolIssue, ({ issue, conversationId }) => {
    if (issue === 'version_mismatch') {
      setProtocolVersionMismatch(true)
    } else if (
      issue === 'resync_required'
      && conversationId
      && conversationId === currentConversationIdRef.current
      && resumingIdRef.current !== conversationId
      && !popoutOwner.owns(conversationId)
    ) {
      void reloadConversation(conversationId, { force: true })
    }
  }, [reloadConversation])

  useTauriEvent(api.onScheduledTasksChanged, ({ run }) => {
    refreshSidebar()
    if (!run) return
    const conversationId = run.conversationId
    if (
      run.status === 'running'
      && conversationId
      && conversationId === currentConversationIdRef.current
      && resumingIdRef.current !== conversationId
      && !popoutOwner.owns(conversationId)
    ) {
      void reloadConversation(conversationId, { force: true })
    }
  }, [popoutOwner, refreshSidebar, reloadConversation])

  useTauriEvent(api.onChatStream, (payload) => {
      const poppedOut = popoutOwner.owns(payload.conversationId)
      // Popout ownership hides main-window display only. Execution identity
      // continues tracking every arm across ownership changes.
      const result = streamLifecycleOwner.receive(payload, { project: !poppedOut })
      const terminal = isStreamTerminal(payload)
      if (terminal) {
        interactionInbox.observe({
          kind: 'runTerminal', conversationId: payload.conversationId, runId: payload.runId,
        })
      }
      if (result.kind === 'ignored') return
      if (!poppedOut && result.kind === 'started') {
        interactionInbox.observe({
          kind: 'runStarted', conversationId: payload.conversationId, runId: payload.runId,
        })
        if (payload.snapshotPendingInteractions) {
          interactionInbox.reconcileRun(payload.conversationId, payload.runId, payload.snapshotPendingInteractions)
        }
        if (
          result.external
          && payload.conversationId === currentConversationIdRef.current
          && resumingIdRef.current !== payload.conversationId
        ) {
          void reloadConversation(payload.conversationId, { force: true })
        }
      }
      if (terminal || result.kind === 'started') syncGeneratingConversationIds()
      if (result.kind === 'ready') finishExternalStreamingRun(result)
  }, [finishExternalStreamingRun, interactionInbox, popoutOwner, reloadConversation, streamLifecycleOwner, syncGeneratingConversationIds])

  useTauriEvent(api.onChatTodo, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    patchAgentTodoState(payload.todoState, payload.revision)
  }, [patchAgentTodoState])

  useTauriEvent(api.onChatPlan, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    patchAgentPlanState(payload.planState)
  }, [patchAgentPlanState])

  useTauriEvent(api.onChatGoal, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) return
    patchGoalState(payload.goalState)
  }, [patchGoalState])

  useTauriEvent(api.onChatTitle, ({ conversationId, revision, title }) => {
    if (currentConversationIdRef.current === conversationId && resumingIdRef.current !== conversationId) {
      setCurrentConversation((previous) => (
        previous && previous.id === conversationId
          ? patchConversationTitle(previous, title, revision)
          : previous
      ))
    }
    setOptimisticSidebarConversations((items) =>
      patchOptimisticConversationTitle(items, conversationId, title))
    refreshSidebar()
  }, [refreshSidebar])

  const refreshAgentMessages = useCallback((id: string) => {
    if (id !== currentConversationIdRef.current || popoutOwner.owns(id)) return
    const lease = captureConversationNavigation()
    void readDisplayWindow(id).then(updated => {
      if (isCurrentConversationNavigation(lease) && !popoutOwner.owns(id)) applyConversationIfCurrent(id, updated)
    }).catch(error => console.error('Failed to refresh agent messages:', error))
  }, [applyConversationIfCurrent, popoutOwner, readDisplayWindow])
  useTauriEvent(api.onChatSubagentIrc, message => {
    if (!message.observation) refreshAgentMessages(message.conversationId)
  }, [refreshAgentMessages])
  useTauriEvent(api.onChatSubagentActivity, refreshAgentMessages, [refreshAgentMessages])

  useTauriEvent(api.onChatHook, (payload) => {
    const currentConversationId = currentConversationIdRef.current
    if (!currentConversationId || payload.conversationId !== currentConversationId) {
      return
    }
    setHookWarning(payload)
  }, [])

  useTauriEvent(api.onChatTool, (payload) => {
      if (popoutOwner.owns(payload.conversationId)) return
      if (!executionOwner.allowsStreamPayload(payload)) return
      // 忽略 invoke 结束后的迟到 tool 事件，否则会重新 setStreaming(true) 卡死输入栏。
      if (!executionOwner.snapshot(payload.conversationId).inFlight) return
      if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
      const result = previewOwner.projectDisplay({ kind: 'tool', payload })
      if (!result.accepted) return
      // 插话卡到了 = 那条「立刻引导」真的进了模型历史，现在才把它从队列里摘掉。
      // （在此之前它一直留着，好让「没赶上轮次边界」退化成运行结束后的自动发送。）
      if (result.confirmedQueueMessageId) {
        queueCommands.confirm(payload.conversationId, result.confirmedQueueMessageId)
      }
  }, [executionOwner, previewOwner, queueCommands])

  // Live sub-agent progress is merged onto its spawning tool card.
  // 流状态行的瞬态一行字（上游重试等）：写进会话流快照，StreamStatusLine 每秒读。
  // 清除有两条路：后端显式 note=null，或正文/思考恢复流动（onChatStream 的 delta 分支）。
  useTauriEvent(api.onChatStatusNote, (payload) => {
    if (!executionOwner.allowsStreamPayload(payload)) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    previewOwner.projectDisplay({ kind: 'status', payload })
  }, [executionOwner, previewOwner])

  useTauriEvent(api.onChatSubagent, (payload) => {
      // An older spawn can still report while a newer parent run is active.
      const inFlight = executionOwner.snapshot(payload.parentConversationId).inFlight
      const preview = inFlight ? previewOwner.summary(payload.parentConversationId) : null
      const matchesPreview = payload.parentRunId
        ? preview?.runId === payload.parentRunId
        : Boolean(payload.parentToolCallId && preview?.toolCalls.some(tool => tool.id === payload.parentToolCallId))
      if (inFlight && matchesPreview
        && executionOwner.allowsStreamPayload({ conversationId: payload.parentConversationId, runId: payload.parentRunId })
        && executionOwner.observe({ kind: 'runEvent', conversationId: payload.parentConversationId, runId: payload.parentRunId })
        && previewOwner.projectDisplay({ kind: 'subagent', payload }).accepted) return
      if (currentConversationIdRef.current !== payload.parentConversationId) return
      setCurrentConversation((prev) => {
        if (!prev || prev.id !== payload.parentConversationId) return prev
        let changed = false
        const messages = prev.messages.map((message) => {
          const tools = messageToolCalls(message)
          const index = payload.parentToolCallId && payload.externalSessionId === undefined
            ? tools.findIndex(item => item.id === payload.parentToolCallId)
            : inFlight ? -1 : findSubagentToolIndex(tools, payload)
          if (index < 0) return message
          changed = true
          const nextTools = tools.map((item, i) => (
            i === index ? mergeSubagentProgress(item, payload) : item
          ))
          return { ...message, toolCalls: nextTools, tool_calls: nextTools }
        })
        return changed ? { ...prev, messages } : prev
      })
  }, [executionOwner, previewOwner])

  useTauriEvent(api.onChatUserPrompt, (payload) => {
      if (popoutOwner.owns(payload.conversationId)) return
      if (!executionOwner.snapshot(payload.conversationId).inFlight) return
      if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
      if (executionOwner.allowsStreamPayload(payload)) previewOwner.projectDisplay({ kind: 'userPrompt', payload })
      // 同时排进「输入框上方」那张面板的队列：消息流里的那条只是痕迹，真正作答在面板上。
      interactionInbox.observe({ kind: 'userPromptRequested', payload })
  }, [executionOwner, interactionInbox, previewOwner])

  useTauriEvent(api.onChatUserPromptResolved, (payload) => {
    interactionInbox.observe({ kind: 'userAnswered', ...payload })
  }, [interactionInbox])

  /** 本地答复成功后立即收起；上游撤回也经同一个队列入口清理。 */
  const dismissPendingUserPrompt = useCallback((conversationId: string, runId: string, interactionId: string) => {
    interactionInbox.observe({ kind: 'userAnswered', conversationId, runId, interactionId })
  }, [interactionInbox])

  useTauriEvent(api.onChatToolConfirm, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    const queued = interactionInbox.observe({ kind: 'toolRequested', payload })
    if (queued && currentConversationIdRef.current === payload.conversationId) {
      // 计划卡一出现就在右侧栏摊开整份计划 —— 卡片上那块小灰框读不完。
      if (isPlanApproval(payload) && payload.argumentsPreview?.trim()) {
        requestDockMarkdownPreview({ title: '计划', text: payload.argumentsPreview })
      }
    }
  }, [executionOwner, interactionInbox])

  useTauriEvent(api.onChatToolConfirmWithdraw, (payload) => {
    interactionInbox.observe({ kind: 'toolWithdrawn', ...payload })
  }, [interactionInbox])

  const resolvePendingToolConfirm = useCallback(async (
    interactionId: string,
    approved: boolean,
    always = false,
    permissionMode: string | null = null,
  ): Promise<boolean> => interactionInbox.respondTool({ interactionId, approved, always, permissionMode }), [interactionInbox])

  useTauriEvent(api.onChatSessionConsent, (payload) => {
    if (popoutOwner.owns(payload.conversationId)) return
    if (!executionOwner.observe({ kind: 'runEvent', conversationId: payload.conversationId, runId: payload.runId })) return
    interactionInbox.observe({ kind: 'consentRequested', payload })
  }, [executionOwner, interactionInbox])

  const resolvePendingSessionConsent = useCallback((granted: boolean): Promise<boolean> => (
    interactionInbox.respondConsent(granted)
  ), [interactionInbox])

  useEffect(() => {
    const conversationId = currentConversation?.id
    if (!conversationId) return
    // 已弹出的会话:主窗只渲染占位卡、不渲染消息,run 边沿事件足够;
    // sync 会把该会话的运行快照(可能数百 KB)白拉到主窗协议状态里。
    if (conversationOccupied) return
    // Retained windows already started a replay when navigation displayed them.
    if (resumingIdRef.current === conversationId) return
    void chatApi.syncConversation(conversationId).catch((error) => {
      console.error('Failed to synchronize chat protocol state:', error)
    })
  }, [currentConversation?.id, conversationOccupied])

  useEffect(() => {
    currentConversationIdRef.current = currentConversation?.id ?? null
  }, [currentConversation?.id])

  useRefreshContextOnSettingsChange(chatView === 'conversation' && !conversationOccupied ? currentConversation : null, refreshContextStats)

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined

    api.onOpenSettings(() => {
      if (cancelled) return
      const path = hashPath()
      if (!path.startsWith('chat')) return
      runAfterLeavingEditors(() => openEmbeddedSettings())
    }).then((dispose) => {
      if (cancelled) {
        dispose()
      } else {
        unlisten = dispose
      }
    })
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [openEmbeddedSettings, runAfterLeavingEditors])


  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    void getSettingsCached().then((settings) => {
      if (cancelled) return
      if (settings.onboardingStatus === 'pending' && !isChatOnboardingRoute(hashPath())) {
        syncOnboardingRoute()
      }
    }).catch((err) => {
      console.error('Failed to check onboarding status:', err)
    })
    return () => {
      cancelled = true
    }
  }, [syncOnboardingRoute])

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined

    api.onChatOpenConversation(async (payload) => {
      if (cancelled || !payload.conversationId) return
      if (tasksLeaveGuardRef.current && !await requestTasksLeave() || cancelled) return
      setChatView('conversation')
      void navigation.openConversation(payload.conversationId, { reload: payload.reload })
      refreshSidebar()
    }).then((dispose) => {
      if (cancelled) dispose()
      else unlisten = dispose
    }).catch(err => console.error(err))

    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [navigation, refreshSidebar, requestTasksLeave])

  const handleConversationFirstCommit = useCallback((conversationId: string, requestId: number) => {
    window.requestAnimationFrame(() => {
      completeConversationTransition(conversationId, requestId)
    })
  }, [])

  const handleNewConversation = useCallback(async () => {
    if (tasksLeaveGuardRef.current && !await requestTasksLeave()) return
    navigation.startNewConversation()
  }, [navigation, requestTasksLeave])

  // 任务页「通过对话创建」：开新对话并把请求预填进输入框，由 Agent 用 schedule action=create / automation action=upsert 完成。
  const handleCreateTaskByChat = useCallback(async (prompt: string) => {
    if (tasksLeaveGuardRef.current && !await requestTasksLeave()) return
    navigation.startNewConversation()
    updateComposerDraft(draftKey(null), (draft) => ({ ...draft, input: prompt }))
  }, [navigation, requestTasksLeave])

  const handleClearChat = useCallback(async () => {
    await navigation.clearCurrentChat()
  }, [navigation])

  const assistantIdentity = useMemo(() => ({
    activeProviderId,
    activeModel,
    projectId: selectedProject?.id ?? null,
    projectName: selectedProject?.name,
    setId: selectedSet?.id ?? null,
  }), [activeModel, activeProviderId, selectedProject?.id, selectedProject?.name, selectedSet?.id])

  const {
    startAssistantChat: handleStartAssistantChat,
    startBuilderChat: handleStartBuilderChat,
    applyAssistant: handleApplyAssistant,
    selectAssistant: handleSelectAssistant,
  } = useAssistantActions({
    currentConversationRef,
    navigation,
    identity: assistantIdentity,
    welcomeKnowledgeBaseIds: draftKnowledgeBaseIds,
    refreshSidebar,
    refreshContextStats,
    applyConversationIfCurrent,
    setStreamErrorForConversation,
    setAssistantStreamStatsByMessageId,
  })

  const ensureConversationForAgentPlan = useCallback(async (
    creation: ReturnType<typeof navigation.beginConversationCreation> | null,
  ) => {
    if (currentConversation) return currentConversation
    if (!creation) throw new Error('缺少创建会话的导航意图')
    let conversation = await chatApi.createConversation(
      activeProviderId || undefined,
      activeModel || undefined,
      selectedProject?.name,
      selectedProject?.id ?? null,
      undefined,
      selectedSet?.id ?? null,
    )
    if (!agentRuntimesEqual(normalizeAgentRuntime(conversation), draftAgentRuntime)) {
      conversation = await chatApi.setAgentRuntime(conversation.id, draftAgentRuntime)
    }
    refreshSidebar()
    navigation.commitCreatedConversation(creation, conversation)
    return conversation
  }, [activeModel, activeProviderId, currentConversation, draftAgentRuntime, navigation, refreshSidebar, selectedProject?.id, selectedProject?.name, selectedSet?.id])

  const handleAgentPlanModeChange = useCallback(async (mode: AgentPlanMode) => {
    const creation = currentConversation ? null : navigation.beginConversationCreation()
    let targetConversationId = currentConversation?.id ?? null
    try {
      const conversation = await ensureConversationForAgentPlan(creation)
      targetConversationId = conversation.id
      const updated = await chatApi.setAgentPlanMode(conversation.id, mode)
      applyConversationIfCurrent(conversation.id, updated)
      void refreshContextStats(updated.id)
      refreshSidebar()
    } catch (err) {
      console.error('Failed to update agent plan mode:', err)
      if (targetConversationId) {
        setStreamErrorForConversation(
          targetConversationId,
          typeof err === 'string' ? err : (err as Error).message || 'Plan 模式切换失败',
        )
      } else if (creation && navigation.isConversationCreationCurrent(creation)) {
        setStreamError(typeof err === 'string' ? err : (err as Error).message || 'Plan 模式切换失败')
      }
    }
  }, [applyConversationIfCurrent, currentConversation, ensureConversationForAgentPlan, navigation, refreshContextStats, refreshSidebar, setStreamErrorForConversation])

  const handleSelectProject = useCallback((project: ChatProject | null) => {
    composerDraftSetters.setWorktree(false)
    setSelectedProject(project)
    setSelectedSet(null)
    setAssistantStreamStatsByMessageId({})
    rememberDisplayedConversation()
    clearDisplayedConversation()
    syncConversationRoute(null)
    setStreamError('')
  }, [clearDisplayedConversation, composerDraftSetters, rememberDisplayedConversation, syncConversationRoute])

  const handleSelectSet = useCallback((set: ChatSet | null) => {
    composerDraftSetters.setWorktree(false)
    setSelectedSet(set)
    setSelectedProject(null)
    setAssistantStreamStatsByMessageId({})
    rememberDisplayedConversation()
    clearDisplayedConversation()
    syncConversationRoute(null)
    setStreamError('')
  }, [clearDisplayedConversation, composerDraftSetters, rememberDisplayedConversation, syncConversationRoute])

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (chatView === 'settings') return
      const mod = e.metaKey || e.ctrlKey
      if (!mod) return
      if (e.key === 'n' || e.key === 'N') {
        e.preventDefault()
        void handleNewConversation()
      }
      if (e.key === 'k' || e.key === 'K') {
        e.preventDefault()
        setSearchOpen((open) => !open)
      }
      const sideAskMod = isMac ? (e.metaKey && !e.ctrlKey) : (e.ctrlKey && !e.metaKey)
      if (
        sideAskMod
        && (e.key === 'e' || e.key === 'E')
        && !e.altKey
        && !e.shiftKey
        && chatView === 'conversation'
        && !conversationOccupied
      ) {
        const target = e.target as HTMLElement | null
        if (target?.closest('.xterm')) return
        e.preventDefault()
        requestDockSideAsk({ toggleIfActive: true })
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [chatView, conversationOccupied, handleNewConversation])

  const applyAssistantStreamStats = useCallback((updatedConv: Conversation) => {
    const lastAssistant = [...updatedConv.messages]
      .reverse()
      .find((message) => message.role === 'assistant')
    const snapshot = previewOwner.timing(updatedConv.id)
    if (!lastAssistant || !snapshot?.startedAt) return

    const elapsedSec = Math.max((Date.now() - snapshot.startedAt) / 1000, 0.1)
    const streamedText = `${snapshot.content}${snapshot.reasoning ? `\n${snapshot.reasoning}` : ''}`
    const tokenEstimate = estimateTokens(
      streamedText.trim().length > 0
        ? streamedText
        : `${lastAssistant.content}${lastAssistant.reasoning ? `\n${lastAssistant.reasoning}` : ''}`,
    )
    const stats: AssistantStreamStats = {
      messageId: lastAssistant.id,
      tokensPerSec: tokenEstimate / elapsedSec,
      reasoningDurationMs: snapshot.reasoningDurationMs,
      reasoningDurationMsBySegmentId: snapshot.reasoningDurationMsBySegmentId,
    }
    setAssistantStreamStatsByMessageId((prev) => ({
      ...prev,
      [lastAssistant.id]: stats,
    }))
  }, [previewOwner])

  const presentSendEvent = useCallback((event: SendPresentationEvent) => {
    if (event.kind === 'created') {
      event.creation?.commit(event.conversation)
      return
    }
    if (event.kind === 'updated') {
      applyConversationIfCurrent(event.conversation.id, event.conversation)
      return
    }
    if (event.kind === 'rejected') {
      if (event.conversationId) {
        setStreamErrorForConversation(event.conversationId, event.error.message)
      } else if (event.creation?.isCurrent()
        || (!event.creation && currentConversationIdRef.current === event.startingConversationId)) {
        setStreamError(event.error.message || '创建对话失败')
      }
      return
    }
    if (event.kind === 'started') {
      const { conversation, content, attachments } = event
      setOptimisticSidebarConversations((items) => [
        optimisticConversationListItem(
          conversation, content, attachments.map((attachment) => attachment.name),
        ),
        ...items.filter((item) => item.id !== conversation.id),
      ])
      syncGeneratingConversationIds()
      if (currentConversationIdRef.current === conversation.id) {
        setStreamErrorForConversation(conversation.id, '')
        setHookWarning(null)
      }
      return
    }
    if (event.kind === 'settled') {
      syncGeneratingConversationIds()
      return
    }
    const { conversationId, outcome } = event
    if (outcome.kind === 'persisted') {
      if (currentConversationIdRef.current === conversationId) {
        applyAssistantStreamStats(outcome.conversation)
        setOptimisticSidebarConversations((items) =>
          settleOptimisticConversationListItems(items, conversationId, outcome.conversation))
        applyConversation(outcome.conversation)
      }
      refreshSidebar()
      return
    }
    console.error('Failed to send message:', outcome.error)
    const keptConversation = outcome.kind === 'persisted_error' ? outcome.conversation : null
    if (keptConversation && currentConversationIdRef.current === conversationId) {
      applyConversation(keptConversation)
    }
    setOptimisticSidebarConversations((items) =>
      settleOptimisticConversationListItems(items, conversationId, keptConversation))
    if (keptConversation) refreshSidebar()
    setStreamErrorForConversation(conversationId, outcome.error.message || '发送失败')
    if (!freezeStreamSnapshot(conversationId)) clearStreamSnapshot(conversationId)
  }, [
    applyAssistantStreamStats, applyConversation, applyConversationIfCurrent,
    clearStreamSnapshot, freezeStreamSnapshot, refreshSidebar,
    setStreamErrorForConversation, syncGeneratingConversationIds,
  ])

  const sendController = useMemo(() => createChatSendController({
    executionOwner,
    previewOwner,
    persistence: chatApi,
    settlementPorts,
    presentation: {
      currentConversationId: () => currentConversationIdRef.current,
      beginCreation: () => {
        const permit = navigation.beginConversationCreation()
        return {
          isCurrent: () => navigation.isConversationCreationCurrent(permit),
          commit: (conversation) => navigation.commitCreatedConversation(permit, conversation),
        }
      },
      present: presentSendEvent,
    },
  }), [executionOwner, navigation, previewOwner, settlementPorts, presentSendEvent])

  const handleSendMessage = useCallback(async (
    content: string,
    attachments: PendingAttachment[] = [],
    options: SendMessageOptions = {},
  ) => {
    const target = options.conversationOverride ?? currentConversation
    if (!options.forceNewConversation && target && resumingIdRef.current === target.id) return false
    const attachmentSkillId = options.embedded ? null : resolveSendSkillId(
      enabledSkills,
      options.skillId !== undefined ? options.skillId : options.forceNewConversation ? null : effectiveSkillId,
      usesChatRuntime,
    )
    const result = await sendController.send({
      content,
      attachments,
      preparation: {
        conversation: options.conversationOverride ?? currentConversation,
        override: Boolean(options.conversationOverride),
        forceNew: Boolean(options.forceNewConversation),
        providerId: activeProviderId,
        model: activeModel,
        projectName: options.embedded ? null : selectedProject?.name ?? null,
        projectId: options.embedded ? null : selectedProject?.id ?? null,
        setId: options.embedded ? null : selectedSet?.id ?? null,
        draft: {
          agentRuntime: options.embedded ? BUILTIN_AGENT_RUNTIME : draftAgentRuntime,
          knowledgeBaseIds: options.embedded || (currentConversation && !options.forceNewConversation)
            ? [] : draftKnowledgeBaseIds,
          forceKnowledgeSearch: options.embedded ? false : draftForceKnowledgeSearch,
          additionalDirectories: options.embedded ? [] : draftAdditionalDirectories,
          thinkingLevel: draftThinkingLevel,
          webSearchMode: draftWebSearchMode,
          rememberedWebSearchMode: loadLastWebSearchMode(),
          replyModels: options.embedded ? [] : draftReplyModels,
          worktree: options.embedded ? false : draftWorktree,
        },
        providerOAuthTypes,
      },
      attachmentSkillId,
      disabledReason: options.embedded ? '' : sendDisabledReason,
      planMessageId: options.planMessageId,
      botDirectReplyTo: options.botDirectReplyTo,
      onPartialConversation: options.onPartialConversation,
      onAccepted: options.onAccepted,
    })
    return result.composerAccepted
  }, [
    activeModel, activeProviderId, currentConversation, draftAgentRuntime,
    draftKnowledgeBaseIds, draftForceKnowledgeSearch, draftAdditionalDirectories,
    draftThinkingLevel, draftReplyModels, draftWebSearchMode, draftWorktree, providerOAuthTypes,
    effectiveSkillId, enabledSkills, usesChatRuntime, selectedProject?.id,
    selectedProject?.name, selectedSet?.id, sendDisabledReason, sendController,
  ])
  const activateExtensionConversation = useCallback(async (id: string | null) => {
    if (!id) { navigation.resetRouteConversation(); return }
    // The navigation owner loads and restores the same stream; keep the extension route.
    await navigation.loadEmbeddedConversation(id)
  }, [navigation])
  const extensionModelRef = useRef({ activeProviderId, activeModel })
  useLayoutEffect(() => {
    extensionModelRef.current = { activeProviderId, activeModel }
  }, [activeProviderId, activeModel])
  const createExtensionConversation = useCallback(async (name: string) => {
    const { activeProviderId, activeModel } = extensionModelRef.current
    const conversation = await chatApi.createConversation(activeProviderId || undefined, activeModel || undefined)
    await chatApi.setAgentRuntime(conversation.id, BUILTIN_AGENT_RUNTIME)
    const updated = await chatApi.updateConversation(conversation.id, { title: name })
    refreshSidebar()
    return updated
  }, [refreshSidebar])
  const sendExtensionMessage = useCallback((conversation: Conversation, content: string, attachments: PendingAttachment[], onAccepted?: () => void) =>
    handleSendMessage(content, attachments, { conversationOverride: conversation, embedded: true, onAccepted }), [handleSendMessage])
  // 历史预置（Lens「在 AI 客户端继续」交接）：用最新 reactive 值（provider/model/project）创建带历史的新会话。
  // 插件市场“使用”：新建对话并发出开场消息；原有单入口插件仍兼容 Skill 绑定。
  // Skill 由会话的 activeSkillId 决定（后端在对话初始化时发现技能），不依赖本地 skills 列表是否已刷新。
  const handleMarketUse = useCallback(async (plugin: MarketPlugin) => {
    if (usesExternalRuntime || usesChatRuntime) {
      throw new Error(uiLang === 'zh' ? '请先切换到内置 Agent 模式，再使用插件。' : 'Switch to the built-in agent to use plugins.')
    }
    await loadSkills()
    const creation = navigation.beginConversationCreation()
    let conversation = await chatApi.createConversation(
      activeProviderId || undefined,
      activeModel || undefined,
      selectedProject?.name,
      selectedProject?.id ?? null,
      null,
      selectedSet?.id ?? null,
    )
    conversation = await chatApi.updateConversation(conversation.id, {
      title: plugin.manifest.name,
      activeSkillId: plugin.manifest.mainSkillId,
    })
    refreshSidebar()
    if (!navigation.commitCreatedConversation(creation, conversation)) return
    const accepted = await handleSendMessage(marketUsePrompt(plugin), [], {
      conversationOverride: conversation,
      skillId: null,
    })
    if (!accepted) throw new Error(uiLang === 'zh' ? '开场消息未发送，请在对话中重试。' : 'The first message was not sent. Retry in the conversation.')
  }, [
    activeModel, activeProviderId, handleSendMessage, loadSkills, navigation, refreshSidebar,
    selectedProject?.id, selectedProject?.name, selectedSet?.id, uiLang, usesChatRuntime, usesExternalRuntime,
  ])

  const importExternalConversation = useCallback(async (
    messages: { role: string; content: string }[],
    attachmentPaths: string[],
  ): Promise<boolean> => {
    const creation = navigation.beginConversationCreation()
    try {
      const conversation = await chatApi.importExternalConversation(
        messages,
        attachmentPaths,
        activeProviderId || undefined,
        activeModel || undefined,
        selectedProject?.id ?? null,
      )
      refreshSidebar()
      navigation.commitCreatedConversation(creation, conversation)
      return true
    } catch (err) {
      console.error('Failed to import external conversation:', err)
      if (navigation.isConversationCreationCurrent(creation)) {
        setStreamError(typeof err === 'string' ? err : (err as Error).message || '导入对话失败')
      }
      return false
    }
  }, [activeModel, activeProviderId, navigation, refreshSidebar, selectedProject?.id])

  const currentQueuedMessages = currentConversation
    ? messageQueue.queued[currentConversation.id] ?? NO_QUEUED_MESSAGES
    : NO_QUEUED_MESSAGES
  const canSteerCurrentConversation =
    (!usesExternalRuntime || activeExternalAgent?.capabilities.steering === 'native')
    && activeReplyModels.length < 2
  const handleSendWhileRunning = useCallback((content: string, attachments: PendingAttachment[], botDirectReply?: BotDirectReplyQuote) => {
    const conversation = currentConversationRef.current
    if (conversation) queueCommands.sendWhileRunning(conversation, content, attachments, botDirectReply)
  }, [queueCommands])

  const handleInsertQueuedMessage = useCallback(async (messageId: string) => {
    const conversation = currentConversationRef.current
    if (!conversation) return
    if (!generatingConversationIdsRef.current.has(conversation.id)) {
      await queueCommands.drain(conversation, messageId)
    } else if (canSteerCurrentConversation) {
      await queueCommands.steer(conversation.id, messageId)
    }
  }, [canSteerCurrentConversation, queueCommands])

  const extensionEntries = useMemo(
    () => catalog
      .filter((p) => extensions.enabled.includes(p.manifest.id))
      .map((p) => ({ id: `extension:${p.manifest.id}` as const, name: p.manifest.name })),
    [extensions.enabled],
  )

  const [closedAsyncQuestions, setClosedAsyncQuestions] = useState<Record<string, string[]>>({})
  const currentConversationId = currentConversation?.id ?? ''
  const currentConversationMessages = currentConversation?.messages
  const asyncQuestionsValue = useMemo(() => {
    const conversationId = currentConversationId
    const closedIds = new Set(closedAsyncQuestions[conversationId] ?? [])
    // A later user turn supersedes earlier questions, including after app restart.
    let hasLaterUser = false
    for (const message of [...(currentConversationMessages ?? [])].reverse()) {
      if (message.role === 'user') hasLaterUser = true
      if (hasLaterUser) {
        for (const tool of message.tool_calls ?? message.toolCalls ?? []) closedIds.add(tool.id)
      }
    }
    return {
      closedIds,
      reply: async (toolId: string, text: string | null) => {
        const conversation = currentConversationRef.current
        if (!conversation || conversation.id !== conversationId) throw new Error('对话已切换，请重试')
        if (text) {
          if (generatingConversationIdsRef.current.has(conversation.id)) {
            handleSendWhileRunning(text, [])
          } else {
            const queued = queueCommands.enqueue(conversation.id, text, [])
            if (!queued) throw new Error('答复未能发送，请重试')
            void queueCommands.drain(conversation)
          }
        }
        setClosedAsyncQuestions((previous) => ({
          ...previous, [conversationId]: [...(previous[conversationId] ?? []), toolId],
        }))
      },
    }
  }, [closedAsyncQuestions, currentConversationId, currentConversationMessages, queueCommands, handleSendWhileRunning])

  const handleRemoveQueuedMessage = useCallback((messageId: string) => {
    const conversationId = currentConversationIdRef.current
    if (!conversationId) return
    queueCommands.remove(conversationId, messageId)
  }, [queueCommands])

  const handleRestoreQueuedMessage = useCallback((messageId: string) => {
    const conversationId = currentConversationIdRef.current
    if (!conversationId) return
    queueCommands.restoreToComposer(conversationId, messageId)
  }, [queueCommands])

  const handleExecuteAgentPlan = useCallback(async (messageId: string) => {
    const conversation = currentConversation
    if (!conversation) return
    if (executionOwner.snapshot(conversation.id).inFlight) {
      setStreamErrorForConversation(conversation.id, '该对话正在生成中，请稍后再试')
      return
    }

    try {
      await handleSendMessage('按这条计划开始执行。', [], {
        conversationOverride: conversation,
        planMessageId: messageId,
      })
    } catch (err) {
      console.error('Failed to execute agent plan:', err)
      setStreamErrorForConversation(
        conversation.id,
        typeof err === 'string' ? err : (err as Error).message || '执行计划失败',
      )
    }
  }, [
    currentConversation,
    executionOwner,
    handleSendMessage,
    setStreamErrorForConversation,
  ])

  const handleSendInteractivePrompt = useCallback((prompt: string) => {
    const trimmed = prompt.trim()
    const conversation = currentConversation
    if (!trimmed || !conversation) return
    if (executionOwner.snapshot(conversation.id).inFlight) {
      handleSendWhileRunning(trimmed, [])
      return
    }
    void handleSendMessage(trimmed, [], { conversationOverride: conversation })
  }, [
    currentConversation,
    executionOwner,
    handleSendMessage,
    handleSendWhileRunning,
  ])

  useEffect(() => {
    let cancelled = false
    const disposers: Array<() => void> = []
    const register = (p: Promise<() => void>) => {
      p.then((dispose) => {
        if (cancelled) dispose()
        else disposers.push(dispose)
      }).catch((err) => console.error(err))
    }

    // 外部发送（如 Lens 交接）的投递不依赖某个一次性事件的时序：
    // 任意可靠时机都主动从后端取走 pending（chat_take_external_sends 幂等，取空即 no-op）。
    void drainExternalSends()
    // 1) 后端就绪事件
    register(api.onChatExternalSendReady(() => {
      if (!cancelled) void drainExternalSends()
    }))
    // 2) 窗口获得焦点 —— 覆盖复用窗口被重新唤起、以及冷启动时就绪事件丢失的情况
    register(
      import('@tauri-apps/api/window')
        .then(({ getCurrentWindow }) =>
          getCurrentWindow().onFocusChanged(({ payload: focused }) => {
            if (!cancelled && focused) void drainExternalSends()
          }),
        ),
    )

    return () => {
      cancelled = true
      disposers.forEach((dispose) => dispose())
    }
  }, [drainExternalSends])

  const {
    updateMessage: handleUpdateMessage,
    deleteMessage: handleDeleteMessage,
    rewindToMessage: handleRewindMessage,
    forkAtMessage: handleForkMessage,
    saveMessageToNote: handleSaveMessageToNote,
    setGroupSelection: handleSetGroupSelection,
    switchBranch: handleSwitchBranch,
  } = useMessageActions({
    currentConversationRef,
    navigation,
    applyConversationIfCurrent,
    applyConversationMeta,
    setStreamErrorForConversation,
    setAssistantStreamStatsByMessageId,
    refreshSidebar,
    refreshContextStats,
    lang: uiLang,
  })

  const presentRunCommandEvent = useCallback((event: RunCommandPresentationEvent) => {
    if (event.kind === 'truncated') {
      applyConversation(event.conversation)
      const removed = new Set(event.removedMessageIds)
      setAssistantStreamStatsByMessageId((prev) => Object.fromEntries(
        Object.entries(prev).filter(([id]) => !removed.has(id)),
      ))
      return
    }
    if (event.kind === 'started') {
      syncGeneratingConversationIds()
      if (currentConversationIdRef.current === event.conversationId) {
        setStreamErrorForConversation(event.conversationId, '')
      }
      return
    }
    if (event.kind === 'persisted') {
      if (currentConversationIdRef.current === event.conversationId) {
        applyAssistantStreamStats(event.conversation)
        applyConversation(event.conversation)
      }
      refreshSidebar()
      return
    }
    if (event.kind === 'failed') {
      setStreamErrorForConversation(event.conversationId, event.error.message)
      if (event.clearPreview) clearStreamSnapshot(event.conversationId)
      else syncGeneratingConversationIds()
      if (currentConversationIdRef.current === event.conversationId) {
        void reloadConversation(event.conversationId)
      }
      return
    }
    if (event.kind === 'rejected') {
      setStreamErrorForConversation(event.conversationId, event.error.message)
      return
    }
    syncGeneratingConversationIds()
  }, [
    applyAssistantStreamStats, applyConversation, clearStreamSnapshot,
    refreshSidebar, reloadConversation, setStreamErrorForConversation,
    syncGeneratingConversationIds,
  ])

  const runCommands = useMemo(() => createChatRunCommands({
    executionOwner,
    previewOwner,
    persistence: chatApi,
    settlementPorts,
    presentation: { present: presentRunCommandEvent },
  }), [executionOwner, previewOwner, settlementPorts, presentRunCommandEvent])

  const handleRegenerateMessage = useCallback(async (messageId: string, newContent?: string) => {
    await runCommands.regenerate({
      conversation: currentConversationRef.current,
      messageId,
      newContent,
    })
  }, [runCommands])

  const handleReplyWithModel = useCallback(async (
    messageId: string, providerId: string, model: string,
  ) => {
    await runCommands.replyWithModel({
      conversation: currentConversationRef.current,
      messageId,
      providerId,
      model,
    })
  }, [runCommands])

  // 底栏档位只属于本地 CLI 沙盒；内置 Agent 的计划与目标走 /plan、/goal 命令。
  const handleComposerModeChange = useCallback(async (value: string) => {
    if (usesExternalRuntime) await handleExternalSandboxChange(value)
  }, [handleExternalSandboxChange, usesExternalRuntime])

  const handleCancelStream = useCallback(async () => {
    const conversationId = currentConversationIdRef.current
    if (
      !conversationId
      || getStreamCoarse().cancelling
      || !(executionOwner.snapshot(conversationId).inFlight || previewOwner.isStreaming(conversationId))
    ) {
      return
    }

    const result = await streamLifecycleOwner.cancelRun(
      conversationId,
      () => chatApi.cancelStream(conversationId),
    )
    if (result.kind === 'failed') {
      console.error('Failed to cancel chat stream:', result.error)
      syncGeneratingConversationIds()
      setStreamErrorForConversation(conversationId, result.error.message)
    }
    if (result.kind !== 'ignored' && result.kind !== 'superseded'
      && currentConversationIdRef.current === conversationId) setStreamCoarse({ cancelling: false })
  }, [executionOwner, previewOwner, setStreamErrorForConversation, streamLifecycleOwner, syncGeneratingConversationIds])

  const displayMessages = executionOwner.overlayMessages(
    currentConversation?.id,
    currentConversation?.messages ?? [],
  )

  const activeBotId = currentConversation?.bot_id ?? currentConversation?.botId ?? null

  const showEmptyHero = chatView === 'conversation'
    && !conversationOccupied
    && !(activeAgentRuntime.kind === 'builtin' && goalDraft) && !goalActive
    && !activeBotId
    && !(currentConversation?.forked_from ?? currentConversation?.forkedFrom)
    && isEmptyChatPresentation(displayMessages.length, streamCoarse)

  // 输入栏是聊天主区里除 MessageList 外最大的常驻子树。把它的 slot 和对象值稳定下来，
  // 配合 InputBar 自身的 memo，侧栏/设置路由等无关状态变化不会再让输入栏重跑整棵树。
  const composerCurrentAssistant = useMemo(
    () => currentAssistantSnapshot
      ? { id: currentAssistantSnapshot.id, name: currentAssistantSnapshot.name }
      : null,
    [currentAssistantSnapshot],
  )
  const composerKnowledgeBaseIds = useMemo(
    () => currentConversation
      ? (currentConversation.knowledge_base_ids ?? currentConversation.knowledgeBaseIds ?? [])
      : draftKnowledgeBaseIds,
    [
      currentConversation,
      draftKnowledgeBaseIds,
    ],
  )
  const composerForceKnowledgeSearch = currentConversation
    ? (currentConversation.force_knowledge_search ?? currentConversation.forceKnowledgeSearch ?? false)
    : draftForceKnowledgeSearch
  const composerAdditionalDirectories = useMemo(
    () => currentConversation
      ? additionalDirectoriesOf(currentConversation)
      : draftAdditionalDirectories,
    [currentConversation, draftAdditionalDirectories],
  )
  const composerContextSlot = useMemo(
    () => (
      <ContextIndicator
        model={usesExternalRuntime ? activeAgentRuntime.externalModel : activeModel}
        providerId={usesExternalRuntime ? undefined : activeProviderId}
        contextState={contextState}
        sessionUsage={currentConversation?.history_usage}
        usageMessages={currentConversation?.messages}
        apiFormats={providerApiFormats}
        messageCount={displayMessages.length}
        lastMessageId={displayMessages[displayMessages.length - 1]?.id}
        loading={contextLoading}
        compressing={contextCompressing}
        generating={streamCoarse.streaming}
        error={contextError}
        usesExternalRuntime={usesExternalRuntime}
        externalAgentId={activeAgentRuntime.externalAgentId}
        onRefresh={handleRefreshContext}
        onCompress={handleCompressContext}
        onStopCompression={handleStopCompression}
        onClear={usesExternalRuntime ? undefined : handleClearContext}
        lang={uiLang}
      />
    ),
    [
      activeModel,
      activeProviderId,
      activeAgentRuntime.externalModel,
      contextCompressing,
      contextError,
      contextLoading,
      contextState,
      currentConversation?.history_usage,
      currentConversation?.messages,
      displayMessages,
      handleClearContext,
      handleCompressContext,
      handleStopCompression,
      handleRefreshContext,
      providerApiFormats,
      streamCoarse.streaming,
      activeAgentRuntime.externalAgentId,
      uiLang,
      usesExternalRuntime,
    ],
  )

  // ---------- Right Dock ----------
  const dock = useRightDock({
    conversationId: currentConversation?.id ?? null,
    projectId: currentConversation ? conversationProject?.id ?? null : selectedProject?.id ?? null,
    agentRuntimeKind: activeAgentRuntime.kind,
    worktreePath: currentConversation?.worktree?.path,
  })
  const {
    open: dockOpen,
    workdir: dockWorkdir,
    toggle: handleToggleDock,
    openGit: handleOpenDockGit,
    openTasks: handleOpenDockTasks,
  } = dock

  // The backend resolves a saved conversation's skill directory itself.
  const draftSkillDirectory = currentConversation?.id ? '' : dockWorkdir
  useEffect(() => {
    skillProjectCwdRef.current = draftSkillDirectory
    void loadSkills()
  }, [currentConversation?.id, draftSkillDirectory, loadSkills])

  const handleSidebarSelectProject = useCallback((project: ChatProject | null) => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => handleSelectProject(project))
  }, [closeMobileDrawer, handleSelectProject, runAfterLeavingEditors])

  const handleSidebarSelectSet = useCallback((set: ChatSet | null) => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => handleSelectSet(set))
  }, [closeMobileDrawer, handleSelectSet, runAfterLeavingEditors])

  const handleSidebarSelectConversation = useCallback((
    id: string,
    conversation?: ConversationListItem | ConversationSearchHit,
    scope?: ConversationSelectionScope,
  ) => {
    const peerTarget = parsePeerDelegatedThreadId(id)
    if (peerTarget) {
      closeMobileDrawer()
      openPeerThreadViewer(peerTarget)
      return
    }
    closeMobileDrawer()
    const focusMessageId =
      conversation && 'match_message_id' in conversation
        ? conversation.match_message_id ?? conversation.matchMessageId ?? undefined
        : conversation && 'matchMessageId' in conversation
          ? conversation.matchMessageId ?? undefined
          : undefined
    const focusReasoning = Boolean(conversation && (
      ('match_field' in conversation && conversation.match_field === 'reasoning')
      || ('matchField' in conversation && conversation.matchField === 'reasoning')
    ))
    runAfterLeavingEditors(() => {
      // 跨项目/集点击必须是一次原子导航。这里仅更新导航上下文，不调用
      // handleSelectProject/handleSelectSet（两者会清空会话并写 #chat）。
      if (scope) {
        setSelectedProject(scope.project)
        setSelectedSet(scope.set)
      }
      if (popoutOwner.owns(id)) {
        markConversationRead(id)
        void chatApi.focusConversationPopout(id)
        occupyConversationInMain(id, conversation ?? currentConversationRef.current)
        return
      }
      if (conversation?.triage?.unread) {
        warmConversationCache.forget(id)
      }
      markConversationRead(id)
      void handleSelectConversation(id, {
        focusMessageId: focusMessageId || undefined,
        focusReasoning,
      })
    }, { restoreCurrentRoute: false })
  }, [closeMobileDrawer, handleSelectConversation, markConversationRead, occupyConversationInMain, popoutOwner, runAfterLeavingEditors, warmConversationCache])

  const handleTimelineOpenConversation = useCallback((id: string, focusMessageId?: string) => {
    const peerTarget = parsePeerDelegatedThreadId(id)
    if (peerTarget) {
      openPeerThreadViewer(peerTarget)
      return
    }
    if (!focusMessageId) {
      handleSidebarSelectConversation(id)
      return
    }
    runAfterLeavingEditors(() => {
      void handleSelectConversation(id, { focusMessageId })
    }, { restoreCurrentRoute: false })
  }, [handleSidebarSelectConversation, handleSelectConversation, runAfterLeavingEditors])

  const voiceCall = useVoiceCall({
    providerId: activeProviderId || '',
    model: activeModel || '',
    lang: uiLang,
    onDelegationComplete: refreshSidebar,
  })

  const handleSidebarNewConversation = useCallback(() => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => void handleNewConversation())
  }, [closeMobileDrawer, handleNewConversation, runAfterLeavingEditors])

  const handleSidebarConversationDeleted = useCallback(() => {
    forgetRememberedChatRoute()
    clearDisplayedConversation()
    // 对话库/中心页删当前会话时只清会话态，别写 #chat 把中心页冲掉
    const path = hashPath()
    if (getRouteConversationId() !== null || path === 'chat' || path === '') {
      syncConversationRoute(null)
    }
    // 不在这里 refreshSidebar。归档会在 persist 之前就清当前会话；提前 refetch
    // 会把尚未 archived 的条目写回侧栏，下面的行跟着上下抽一截。调用方在写盘
    // 之后自己 loadSidebarData / onConversationsChanged。
  }, [clearDisplayedConversation, syncConversationRoute])

  const handleSidebarForceDropConversation = useCallback((id: string) => {
    // B3：侧栏删除时强制清掉该会话的 in-flight/快照/乐观项，
    // 使乐观合并不再保留它（删"generating"会话也能立即从侧栏消失）。
    dropConversationLocally(id)
    clearRunMark(id)
  }, [clearRunMark, dropConversationLocally])

  // 侧栏真实列表 refetch 落地 → 剪掉不再生成中的乐观条目。乐观项的生命期是
  // 「发送 → settle（原地换成模型标题，SwapTitle 播打字机）→ 下一次 refetch 接管」：
  // settle 时不能立即剪（refetch 未落地、新会话在真实列表里还没有，剪了行就卸载一帧、
  // 重建后打字机不播）；refetch 落地后真实条目已就位（同 key 无缝接管），或该会话已被
  // 归档/删除（不该再并回）——两种情况都该剪。仍在 generating 的保留（长跑 run 期间
  // 任何无关刷新不得把乐观标题打回「新对话」）。
  const handleSidebarConversationsLoaded = useCallback(() => {
    if (getScheduleRoute().view === 'workspaces') setWorkspaceRefreshKey(value => value + 1)
    setOptimisticSidebarConversations((prev) =>
      pruneSettledOptimisticItems(prev, generatingConversationIdsRef.current))
  }, [])

  const openSidebarConversation = useMemo(() => {
    if (!currentConversation) return null
    return optimisticConversationListItem(
      currentConversation,
      conversationLastMessageContent(currentConversation),
    )
  }, [currentConversation])

  const settingsPanelActive = chatView === 'settings'

  const handleSidebarOpenExtensionsItem = useCallback((item: ExtensionsNavItem) => {
    closeMobileDrawer()
    // 设置页开着时点扩展项：先走退场（会 flush 自动保存），否则设置页被硬切走、动画不播。
    // 侧栏在设置页下常驻可点（见下方 collapsed 注释）后这条路径才可达。
    runAfterLeavingEditors(() => openExtensionsItem(item))
  }, [closeMobileDrawer, openExtensionsItem, runAfterLeavingEditors])

  const handleSidebarOpenSettings = useCallback((tab?: 'about' | 'sessions') => {
    closeMobileDrawer()
    if (settingsPanelActive && !tab) {
      if (settingsRef.current) {
        settingsRef.current.requestClose()
      } else {
        handleSettingsClose()
      }
      return
    }
    runAfterLeavingEditors(() => {
      openEmbeddedSettings(tab ?? 'chat')
    })
  }, [closeMobileDrawer, settingsPanelActive, handleSettingsClose, openEmbeddedSettings, runAfterLeavingEditors])

  // 侧栏账户菜单：语言切换 / 用量。都是全局行为，所以留在 Chat 这层，
  // 侧栏只负责触发（它拿不到 settings 也不该自己全量保存）。
  const handleSidebarSelectLang = useCallback((next: Lang) => {
    setUiLang(next)
    void (async () => {
      try {
        await updateSettingsCached((settings) => ({ ...settings, settingsLanguage: next }))
      } catch (err) {
        console.error('Failed to save UI language:', err)
      }
    })()
  }, [])

  const handleSidebarOpenUsage = useCallback(() => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => {
      openEmbeddedSettings('usage')
    })
  }, [closeMobileDrawer, openEmbeddedSettings, runAfterLeavingEditors])

  const handleSidebarSearchOpenChange = useCallback((open: boolean) => {
    if (open) {
      runAfterLeavingSettings(() => setSearchOpen(true))
      return
    }
    setSearchOpen(false)
  }, [runAfterLeavingSettings])

  // 中心页（专家/技能/MCP）去掉了整行「返回聊天」顶栏后，窗口顶部不再可拖拽；
  // 且侧栏收起时页面上没有任何展开侧栏/离开中心页的入口（会被困住）。
  // 用一条浮在内容 padding 区上的细拖拽带兜底：始终可拖动窗口，
  // 侧栏收起时在带内浮出「展开侧栏 + 新建聊天」，与会话页收起态的顶栏行为一致。
  // 带高 24px（低于各中心页 pt-7/py-6 的内容起点），不遮挡任何可交互内容；
  // 收起态按钮行复用会话页收起态顶栏的同一套行高/缩进类（52px 行 + mac 交通灯缩进），
  // 保证收起/展开、中心页/会话页之间按钮位置完全不跳。
  //
  // 仅 macOS 需要：Windows / Linux 的 ChatTitlebar 是一条常驻全宽带，
  // 拖拽区与那两枚按钮本就在带里且不随侧栏收展移动，这条兜底带纯属重复。
  const centerPageTopStrip = usesNativeTitlebar ? (
    <div className="absolute inset-x-0 top-0 z-20 h-6" data-tauri-drag-region>
      {sidebarCollapsed && (
        <div
          className={`chat-titlebar-row ${chatTitlebarRowClass} ${chatTitlebarMacInsetClass} chat-titlebar-row--collapsed-mac`}
          data-tauri-drag-region
        >
          <ChatTitlebarActions
            sidebarExpanded={false}
            onToggleSidebar={() => setSidebarCollapsedPersisted(false)}
            onNewConversation={() => void handleNewConversation()}
          />
        </div>
      )}
    </div>
  ) : null

  // 中心页为上方那条收起态按钮行让出的高度（Windows / Linux 无此行，见 centerPageTopStrip）。
  const centerPagePadTop = usesNativeTitlebar && sidebarCollapsed ? 'pt-12' : ''
  // 扩展中心页共用的外壳：与会话主区同款浮起卡片（见 .chat-center-page）。
  // 六个中心页共用 key="center"：React 复用同一个 div，入场动画只在「从会话页进来」时跑一次。
  // 各页各自 key 的话每次互切都是新节点 → 重播 opacity 0→1，中间几帧透出背景，就是那下闪。
  const centerPageClass = `chat-motion-view-in chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col ${centerPagePadTop}`
  const worksPageClass = `chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col ${centerPagePadTop}`

  const handleOpenConversationPopout = useCallback(async (conversationId: string) => {
    try {
      const change = await popoutOwner.open(conversationId)
      setExclusiveConversationIds(change.next)
      await navigation.reconcilePopouts(change.previous, change.next)
    } catch (err) {
      const message = typeof err === 'string' ? err : (err as Error).message || i18n[uiLang].chatPopoutLimit
      setPopoutNotice(message)
    }
  }, [navigation, popoutOwner, uiLang])

  const handleDockConversationPopout = useCallback(async (conversationId: string) => {
    try {
      const change = await popoutOwner.close(conversationId)
      setExclusiveConversationIds(change.next)
      await navigation.reconcilePopouts(change.previous, change.next)
    } catch (err) {
      setPopoutNotice(typeof err === 'string' ? err : (err as Error).message || '无法收回独立窗口')
    }
  }, [navigation, popoutOwner])

  const [handoffConversationId, setHandoffConversationId] = useState<string | null>(null)

  // 会话页顶栏控件。非 mac 渲染进全宽标题栏带（单行 chrome），mac 仍留在主区 52px 顶栏。
  const conversationTitlebarControls = useMemo(() => (
    <ConversationTitlebarControls
      readOnly={resuming}
      activeAgentRuntime={activeAgentRuntime}
      externalAgent={activeExternalAgent}
      draftProjectId={selectedProject?.id}
      conversation={currentConversation}
      runtimeLocked={Boolean(currentConversation?.runtime_locked) || conversationOccupied}
      usesExternalRuntime={usesExternalRuntime}
      usesChatRuntime={usesChatRuntime}
      activeProviderId={activeProviderId}
      activeModel={activeModel}
      thinkingLevel={
        currentConversation
          ? (currentConversation.thinking_level
              ?? currentConversation.thinkingLevel
              ?? draftThinkingLevel)
          : draftThinkingLevel
      }
      approvalPolicy={approvalPolicy}
      dockOpen={dockOpen}
      uiLang={uiLang}
      onRuntimeChange={handleRuntimeChange}
      onExternalModelChange={handleExternalModelChange}
      onModelChange={handleModelChange}
      onThinkingLevelChange={handleThinkingLevelChange}
      onApprovalPolicyChange={handleApprovalPolicyChange}
      onSandboxChange={handleExternalSandboxChange}
      busy={isCurrentConversationBusy() || streamCoarse.streaming || streamCoarse.streamFrozen || streamCoarse.cancelling}
      onOpenPopout={(conversationId) => { void handleOpenConversationPopout(conversationId) }}
      onOpenHandoff={setHandoffConversationId}
      onToggleDock={handleToggleDock}
      workdir={dock.workspaceWorkdir}
      workspaceReadOnly={dock.workspaceReadOnly}
      projectName={selectedProject?.name || conversationProject?.name || null}
      onOpenGitPanel={handleOpenDockGit}
      onOpenTasks={handleOpenDockTasks}
      onOpenConversation={handleSidebarSelectConversation}
      historyBranches={currentConversation && !usesExternalRuntime ? {
        revision: currentConversation.revision,
        disabled: isCurrentConversationBusy() || streamCoarse.streaming || streamCoarse.streamFrozen || streamCoarse.cancelling || conversationOccupied,
        onSwitch: handleSwitchBranch,
      } : null}
      environment={(() => {
        const worktree = currentConversation?.worktree ?? null
        const started = Boolean(currentConversation && !currentConversationIsBlank)
        return {
          worktree: worktree ? true : draftWorktree,
          worktreeBranch: worktree?.branch ?? null,
          // 已有 worktree 或已开始的对话不能再切换；绑定原目录的外部会话由后端拒绝。
          locked: Boolean(worktree) || started,
          onChange: composerDraftSetters.setWorktree,
        }
      })()}
      usage={{
        conversation: currentConversation,
        draftProjectId: selectedProject?.id,
        providerId: activeProviderId,
        externalAgentId: usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? null : null,
        externalAccount: activeExternalAgent?.capabilities.account === 'native',
      }}
      contextState={contextState}
    />
  ), [
    activeAgentRuntime,
    activeExternalAgent,
    activeModel,
    activeProviderId,
    approvalPolicy,
    currentConversation,
    dockOpen,
    draftThinkingLevel,
    handleApprovalPolicyChange,
    handleExternalSandboxChange,
    handleExternalModelChange,
    handleModelChange,
    handleOpenConversationPopout,
    handleRuntimeChange,
    handleThinkingLevelChange,
    handleToggleDock,
    dock.workspaceWorkdir,
    dock.workspaceReadOnly,
    handleOpenDockGit,
    handleOpenDockTasks,
    handleSidebarSelectConversation,
    handleSwitchBranch,
    isCurrentConversationBusy,
    conversationOccupied,
    conversationProject?.name,
    currentConversationIsBlank,
    draftWorktree,
    composerDraftSetters,
    contextState,
    resuming,
    selectedProject?.id,
    selectedProject?.name,
    streamCoarse.streaming,
    streamCoarse.streamFrozen,
    streamCoarse.cancelling,
    uiLang,
    usesChatRuntime,
    usesExternalRuntime,
  ])

  const handleTitlebarToggleSidebar = useCallback(() => {
    if (sidebarCollapsed) setSidebarCollapsedPersisted(false)
    else handleCollapseSidebar()
  }, [handleCollapseSidebar, setSidebarCollapsedPersisted, sidebarCollapsed])
  const handleTitlebarNewConversation = useCallback(() => {
    closeMobileDrawer()
    runAfterLeavingEditors(() => void handleNewConversation())
  }, [closeMobileDrawer, handleNewConversation, runAfterLeavingEditors])
  const handleDismissHookWarning = useCallback(() => setHookWarning(null), [])
  const handleCloseImageViewer = useCallback(() => setImageViewer(null), [])

  const inputBarProps = useMemo<InputBarProps>(() => resuming ? {
    conversationId: currentConversation?.id, usesExternalRuntime, autoFocus: true,
    onSend: () => false, disabled: true, draftOnly: true,
  } : ({
    onSend: handleSendMessage,
    onSendWhileRunning: savingSelection ? undefined : handleSendWhileRunning,
    disabled: savingSelection || isCurrentConversationBusy(),
    onCancel: handleCancelStream,
    cancelVisible: streamCoarse.streaming,
    cancelling: streamCoarse.cancelling,
    onOpenSettings: handleOpenChatSettings,
    onOpenTools: openSkillCenter,
    onNewChat: handleNewConversation,
    onReloadSkills: handleReloadSkills,
    onCompactContext: handleCompressContext,
    onClearChat: handleClearChat,
    enabledTools,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason,
    agentPlanState: currentConversation?.agent_plan_state ?? currentConversation?.agentPlanState ?? null,
    agentTodoState: currentConversation?.agent_todo_state ?? currentConversation?.agentTodoState ?? null,
    onAgentPlanModeChange: handleAgentPlanModeChange,
    usesChatRuntime,
    enabledSkills: usesChatRuntime ? [] : slashSkills,
    onOpenSkillSettings: openSkillCenter,
    projectId: selectedProject?.id ?? conversationProject?.id,
    workspacePicker: currentConversation ? undefined : {
      project: selectedProject,
      worktree: draftWorktree,
      onWorktreeChange: composerDraftSetters.setWorktree,
      onSelectProject: handleSidebarSelectProject,
      onCreateProject: () => createProjectRef.current?.(),
    },
    selectedSet,
    onSelectSet: handleSidebarSelectSet,
    currentAssistant: activeBotId ? null : composerCurrentAssistant,
    onOpenAssistantCenter: activeBotId ? undefined : openAssistantCenter,
    onSelectAssistant: activeBotId ? undefined : handleSelectAssistant,
    autoFocus: true,
    usesExternalRuntime,
    externalAgentName: activeAgentRuntime.externalAgentId ?? null,
    conversationId: currentConversation?.id ?? null,
    botId: activeBotId,
    inputHistory: currentConversation?.messages
      .filter((message) => message.role === 'user' && !isBotSyntheticUserMessage(message.content)
        && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
      .map((message) => message.content),
    onLoadInputHistory: isPartialConversation(currentConversation) ? loadInputHistory : undefined,
    knowledgeBaseIds: composerKnowledgeBaseIds,
    onChangeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    forceKnowledgeSearch: composerForceKnowledgeSearch,
    onToggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    additionalDirectories: composerAdditionalDirectories,
    onChangeAdditionalDirectories: handleChangeAdditionalDirectories,
    additionalDirectoryPrimaryRoot: selectedProject?.root_path ?? selectedProject?.rootPath ?? null,
    mcpServers,
    onToggleMcpServer: handleToggleMcpServer,
    webSearchMode: activeWebSearchMode,
    onSetWebSearchMode: handleSetWebSearchMode,
    builtinWebSearchSupported: activeBuiltinWebSearchSupported,
    replyModels: activeBotId ? [] : activeReplyModels,
    onChangeReplyModels: activeBotId ? undefined : handleChangeReplyModels,
    contextSlot: composerContextSlot,
    modeOptions: composerModes.options,
    modeValue: composerModes.current,
    onModeChange: handleComposerModeChange,
    presetOptions: composerPresets.options,
    presetValue: composerPresets.current,
    onPresetChange: handleExternalPresetChange,
    presetLocked: Boolean(currentConversation) && !currentConversationIsBlank,
    presetLockedReason: i18n[uiLang].chatAgentPresetLocked,
  }), [
    resuming,
    activeBotId,
    activeAgentRuntime.externalAgentId,
    activeBuiltinWebSearchSupported,
    activeReplyModels,
    activeWebSearchMode,
    composerModes,
    composerDraftSetters,
    draftWorktree,
    handleSidebarSelectProject,
    composerPresets,
    composerContextSlot,
    composerCurrentAssistant,
    composerForceKnowledgeSearch,
    composerKnowledgeBaseIds,
    composerAdditionalDirectories,
    loadInputHistory,
    conversationProject,
    currentConversation,
    currentConversationIsBlank,
    enabledTools,
    handleAgentPlanModeChange,
    handleReloadSkills,
    handleCancelStream,
    handleChangeKnowledgeBaseIds,
    handleChangeAdditionalDirectories,
    handleChangeReplyModels,
    handleClearChat,
    handleCompressContext,
    handleComposerModeChange,
    handleExternalPresetChange,
    handleOpenChatSettings,
    handleSendWhileRunning,
    handleSelectAssistant,
    handleSendMessage,
    handleSetWebSearchMode,
    handleSidebarSelectSet,
    handleToggleForceKnowledgeSearch,
    handleToggleMcpServer,
    handleNewConversation,
    isCurrentConversationBusy,
    savingSelection,
    mcpServers,
    openAssistantCenter,
    openSkillCenter,
    selectedProject,
    selectedSet,
    slashSkills,
    streamCoarse,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason,
    uiLang,
    usesChatRuntime,
    usesExternalRuntime,
  ])

  const messageListProps = useMemo<MessageListProps>(() => {
    const conversation = currentConversation
    const history = {
      conversationId: conversation?.id,
      botId: activeBotId,
      externalAgentId: usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? undefined : undefined,
      messages: displayMessages,
      agentHandoffs: conversation?.agent_handoffs,
      externalHistory: conversation?.external_history,
      forkOrigin: conversation?.forked_from ?? conversation?.forkedFrom,
      onOpenConversation: handleTimelineOpenConversation,
      historyGap: conversation?.history_gap,
      historyStart: conversation?.history_start ?? 0,
      historyTurnCount: conversation?.history_turn_count,
      historyRevision: conversation?.revision,
      historyDirectory: conversation?.history_directory ?? EMPTY_HISTORY_DIRECTORY,
      historyArtifacts: conversation?.history_artifacts,
      agentPlanState: conversation?.agent_plan_state ?? conversation?.agentPlanState,
      sessionProviderId: conversation?.provider_id,
      sessionModel: conversation?.model,
      groupSelections: conversation?.group_selections ?? conversation?.groupSelections,
      lang: uiLang,
    }
    if (resuming) return {
      ...history, contextState, renderRequestId: conversationRenderRequestId, onInitialRender: handleConversationFirstCommit,
    }
    return {
      ...history,
      contextState,
      historyLoadError: historyLoadError?.conversationId === currentConversation?.id
        ? historyLoadError?.message : null,
      onLoadHistory: navigation.loadHistoryPage,
      onFocusHistoryMessage: navigation.focusHistoryMessage,
      renderRequestId: conversationRenderRequestId,
      onInitialRender: handleConversationFirstCommit,
      assistantStreamStatsByMessageId,
      onUpdateMessage: handleUpdateMessage,
      onRegenerateMessage: handleRegenerateMessage,
      onReplyWithModel: (
        usesExternalRuntime || activeAgentPlanMode !== 'act' || Boolean(activeBotId)
          ? undefined
          : handleReplyWithModel
      ),
      onForkMessage: handleForkMessage,
      onRewindMessage: handleRewindMessage,
      onDeleteMessage: handleDeleteMessage,
      messageDeleteLabel: usesExternalRuntime ? i18n[uiLang].dialogDelete : i18n[uiLang].chatMessageRemoveFromBranch,
      onSaveMessageToNote: handleSaveMessageToNote,
      onExecuteAgentPlan: handleExecuteAgentPlan,
      onSendPrompt: handleSendInteractivePrompt,
      onSetGroupSelection: handleSetGroupSelection,
      compactionInProgress: contextCompressing,
      animateClearBoundaryId: animateClearBoundaryId,
      focusMessageId: messageFocus?.messageId,
      focusReasoning: messageFocus?.reasoning,
      onFocusMessageHandled: () => setMessageFocus(null),
    }
  }, [
    resuming,
    animateClearBoundaryId,
    assistantStreamStatsByMessageId,
    contextCompressing,
    contextState,
    currentConversation,
    historyLoadError,
    conversationRenderRequestId,
    displayMessages,
    navigation.focusHistoryMessage,
    navigation.loadHistoryPage,
    handleConversationFirstCommit,
    handleTimelineOpenConversation,
    handleDeleteMessage,
    handleExecuteAgentPlan,
    handleSendInteractivePrompt,
    handleForkMessage,
    handleRegenerateMessage,
    handleReplyWithModel,
    handleRewindMessage,
    handleSaveMessageToNote,
    handleSetGroupSelection,
    handleUpdateMessage,
    uiLang,
    messageFocus,
    usesExternalRuntime,
    activeAgentRuntime.externalAgentId,
    activeAgentPlanMode,
    activeBotId,
  ])

  const cancellingInteractions = currentConversation ? executionOwner.isCancellationRequested(currentConversation.id) : false
  const pendingSlot = useMemo(() => cancellingInteractions ? null : (
    <PendingInteractionSlot
      snapshot={interactionSnapshot}
      activeAgentRuntime={activeAgentRuntime}
      onResolveToolConfirm={resolvePendingToolConfirm}
      onResolveSessionConsent={resolvePendingSessionConsent}
      onDismissUserPrompt={dismissPendingUserPrompt}
      onPersistApprovedSandbox={persistApprovedExternalSandbox}
    />
  ), [
    activeAgentRuntime, cancellingInteractions, dismissPendingUserPrompt, interactionSnapshot, persistApprovedExternalSandbox,
    resolvePendingSessionConsent, resolvePendingToolConfirm,
  ])

  const showConversationDock = chatView === 'conversation' && !conversationOccupied
    && (!usesChatRuntime || Boolean(dock.subagent.selection) || (dockOpen && (dock.preview?.kind === 'file' || dock.tab === 'side_ask')))
  // 切往设置页或中心页时保留已挂载的 RightDock（折叠态不渲染工具栏、暂停轮询，且不强杀正在运行的 PTY 终端）。
  const [dockMounted, setDockMounted] = useState(showConversationDock)
  if (showConversationDock && !dockMounted) setDockMounted(true)
  const mobileDrawerVisible = isMobileViewport && !sidebarCollapsed && !settingsPanelActive && chatView !== 'onboarding'
  const remoteWeb = isRemoteWebSession()
  useEffect(() => {
    if (!mobileDrawerVisible) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeMobileDrawer()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [closeMobileDrawer, mobileDrawerVisible])
  useEffect(() => {
    if (!isMobileViewport || settingsPanelActive || chatView === 'onboarding' || (showConversationDock && dockOpen) || Boolean(activeImageViewerItem)) {
      return
    }
    let startX = 0
    let startY = 0
    let tracking = false
    const onTouchStart = (event: TouchEvent) => {
      if (event.touches.length !== 1) {
        tracking = false
        return
      }
      const target = event.target as HTMLElement | null
      if (target?.closest('pre, table, input, textarea, [data-swipe-ignore]')) {
        tracking = false
        return
      }
      const touch = event.touches[0]
      if (!touch) return
      if (!mobileDrawerVisible && touch.clientX > 26) {
        tracking = false
        return
      }
      startX = touch.clientX
      startY = touch.clientY
      tracking = true
    }
    const onTouchEnd = (event: TouchEvent) => {
      if (!tracking) return
      tracking = false
      const touch = event.changedTouches[0]
      if (!touch) return
      const dx = touch.clientX - startX
      const dy = touch.clientY - startY
      if (Math.abs(dx) < 56 || Math.abs(dx) <= Math.abs(dy) * 1.5) return
      if (!mobileDrawerVisible && dx > 56) {
        setSidebarCollapsedPersisted(false)
      } else if (mobileDrawerVisible && dx < -56) {
        closeMobileDrawer()
      }
    }
    const onTouchCancel = () => {
      tracking = false
    }
    window.addEventListener('touchstart', onTouchStart, { passive: true })
    window.addEventListener('touchend', onTouchEnd, { passive: true })
    window.addEventListener('touchcancel', onTouchCancel, { passive: true })
    return () => {
      window.removeEventListener('touchstart', onTouchStart)
      window.removeEventListener('touchend', onTouchEnd)
      window.removeEventListener('touchcancel', onTouchCancel)
    }
  }, [
    activeImageViewerItem,
    chatView,
    closeMobileDrawer,
    dockOpen,
    isMobileViewport,
    mobileDrawerVisible,
    setSidebarCollapsedPersisted,
    settingsPanelActive,
    showConversationDock,
  ])
  // 侧栏 / 右侧面板开合时，主区内容平移到新位置（只动 transform，不逐帧重排）。
  // 手机端侧栏和右侧 Dock 都是覆盖抽屉，不需要平移底层主区。
  const [panelRow, setPanelRow] = useState<HTMLDivElement | null>(null)
  usePanelShiftMotion(
    panelRow,
    isMobileViewport
      ? '00'
      : `${sidebarCollapsed || settingsPanelActive ? 0 : 1}${showConversationDock && dockOpen ? 1 : 0}`,
    chatView,
  )
  return (
    <LangContext.Provider value={uiLang}>
    <AsyncQuestionsContext.Provider value={asyncQuestionsValue}>
    <Profiler id="ChatShell" onRender={onChatPerfProfiler}>
    <ChatDockTabContext.Provider value={dock.showTab}>
    <VoiceCallContext.Provider value={voiceCall}>
    <BotDirectHistoryProvider botId={chatView === 'conversation' ? activeBotId : null} conversationId={currentConversation?.id ?? null}
      onOpen={dockOpen ? dock.close : undefined} onOpenTopic={handleTimelineOpenConversation}>
      <div
        className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}
        data-mobile-drawer-open={mobileDrawerVisible ? '1' : undefined}
      >
      {/* 引导页整窗铺满：不渲染标题栏带，窗口三键由引导页自己的顶栏承载。 */}
      {!usesNativeTitlebar && chatView !== 'onboarding' && (
        <ChatTitlebar
          sidebarExpanded={!sidebarCollapsed}
          /* 与下方 <Sidebar collapsed> 取反同源：设置页里侧栏也是收起的，
             只看 sidebarCollapsed 会在设置页多留一侧栏宽的空档。 */
          sidebarVisible={!(sidebarCollapsed || settingsPanelActive)}
          settingsMode={settingsPanelActive}
          onToggleSidebar={handleTitlebarToggleSidebar}
          onNewConversation={handleTitlebarNewConversation}
          dockVisible={showConversationDock && dockOpen}
          dockWidth={dock.width}
          dockToolbarRef={setDockToolbarHost}
          onToggleDock={showConversationDock ? handleToggleDock : undefined}
        >
          {chatView === 'conversation'
            ? (activeImageViewerItem
              ? <div ref={setImageViewerToolbarHost} className="flex min-w-0 flex-1 items-center gap-2 pr-2" data-tauri-drag-region />
              : <BotDirectHistoryTitlebar>{conversationTitlebarControls}</BotDirectHistoryTitlebar>)
            : chatView === 'automations'
              ? <div ref={setAutomationToolbarHost} className="flex min-w-0 flex-1 items-center pr-2" data-tauri-drag-region />
              : null}
        </ChatTitlebar>
      )}
      {/* relative：收起中的侧面板以绝对定位浮在这一行上层淡出。 */}
      <div ref={setPanelRow} className="relative flex min-h-0 w-full flex-1">
        {chatView !== 'onboarding' ? (
        /* 设置页自带 200px 导航栏，聊天侧栏此时借用已有的折叠过渡整体滑出（不再直接卸载，
           否则左列会先空一帧、且关闭时侧栏是瞬间 pop 回来的）。退场期保持折叠，
           等视图真正切回会话后再滑入，与会话页入场同时发生 —— 否则侧栏会在设置页
           淡出的同时把它挤窄。 */
        <ChatSidebarPane
          onRender={onChatPerfProfiler}
          lang={uiLang}
          currentConversationId={currentConversation?.id}
          generatingConversationIds={generatingConversationIds}
          waitingConversations={interactionSnapshot.waitingConversations}
          conversationRunMarks={conversationRunMarks}
          optimisticConversations={optimisticSidebarConversations}
          openConversation={openSidebarConversation}
          createProjectRef={createProjectRef}
          selectedProject={selectedProject}
          onSelectProject={handleSidebarSelectProject}
          selectedSet={selectedSet}
          onSelectSet={handleSidebarSelectSet}
          onSelectConversation={handleSidebarSelectConversation}
          onNewConversation={handleSidebarNewConversation}
          onOpenInPopout={remoteWeb ? undefined : handleOpenConversationPopout}
          onConversationDeleted={handleSidebarConversationDeleted}
          onForceDropConversation={handleSidebarForceDropConversation}
          onConversationsLoaded={handleSidebarConversationsLoaded}
          onOpenExtensionsItem={handleSidebarOpenExtensionsItem}
          onOpenSettings={handleSidebarOpenSettings}
          onSelectLang={handleSidebarSelectLang}
          onOpenUsage={handleSidebarOpenUsage}
          settingsActive={settingsPanelActive}
          extensionsActive={extensionsActive}
          extensionEntries={extensionEntries}
          collapsed={sidebarCollapsed || settingsPanelActive}
          onToggleCollapsed={handleCollapseSidebar}
          width={sidebarWidth}
          onWidthChange={handleSidebarWidthChange}
          refreshKey={sidebarRefreshKey}
          profileRefreshKey={sidebarProfileRefreshKey}
          searchOpen={searchOpen}
          onSearchOpenChange={handleSidebarSearchOpenChange}
        />
        ) : null}
        {mobileDrawerVisible && (
          <div
            className="chat-mobile-drawer-backdrop"
            onClick={closeMobileDrawer}
            aria-hidden="true"
          />
        )}

        <ChatRouteKeepAlive
          activeKey={chatView === 'conversation' || chatView === 'settings' ? chatView : 'center'}
          releaseSettings={releaseSettings}
        >
        {chatView === 'onboarding' ? (
          <div className="flex min-h-0 min-w-0 flex-1 flex-col">
            <Suspense fallback={null}>
              <OnboardingShell
                windowControls={usesNativeTitlebar ? null : <WindowControls />}
                onComplete={handleOnboardingExit}
                onSkip={handleOnboardingExit}
                onSettingsChange={handleSettingsChange}
              />
            </Suspense>
          </div>
        ) : chatView === 'settings' ? (
          <ChatSettingsPane
            settingsRef={settingsRef}
            className={`flex min-h-0 min-w-0 flex-1 flex-col${
              !usesNativeTitlebar && settingsPanelActive ? ' settings-embedded-under-strip' : ''
            }`}
            initialTab={settingsRoute.tab}
            onTabChange={openEmbeddedSettings}
            reserveTrafficLightSpace={usesNativeTitlebar}
            onClose={handleSettingsClose}
            onSettingsChange={handleSettingsChange}
            onReady={emitContentReady}
            renderSessionCenter={(lang) => (
              <Suspense fallback={null}>
                <SessionCenter
                  lang={lang}
                  currentConversationId={currentConversation?.id}
                  generatingConversationIds={generatingConversationIds}
                  onSelectConversation={handleSidebarSelectConversation}
                  onConversationDeleted={handleSidebarConversationDeleted}
                  onForceDropConversation={handleSidebarForceDropConversation}
                  onConversationsChanged={refreshSidebar}
                />
              </Suspense>
            )}
            renderPluginCenter={() => (
              <Suspense fallback={null}>
                {pluginSection === 'skill' ? (
                  <SkillCenter
                    heading={<PluginCenterHeading value="skill" onChange={openPluginsSettings} />}
                    onSkillsChanged={() => void loadSkills()}
                    projectCwd={dockWorkdir || undefined}
                  />
                ) : pluginSection === 'mcp' ? (
                  <McpCenter
                    conversationId={currentConversation?.id}
                    heading={<PluginCenterHeading value="mcp" onChange={openPluginsSettings} />}
                  />
                ) : pluginSection === 'extensions' ? (
                  <ExtensionCenter
                    heading={<PluginCenterHeading value="extensions" onChange={openPluginsSettings} />}
                    id={null}
                    onOpen={id => handleSidebarOpenExtensionsItem(`extension:${id}`)}
                  />
                ) : (
                  <MarketPage
                    heading={<PluginCenterHeading value="plugins" onChange={openPluginsSettings} />}
                    selectedId={selectedPluginId}
                    onSelectId={selectPlugin}
                    onUse={handleMarketUse}
                    onSkillsChanged={() => void loadSkills()}
                  />
                )}
              </Suspense>
            )}
            lang={uiLang}
            onOpenSettings={handleSidebarOpenSettings}
            onSelectLang={handleSidebarSelectLang}
            onOpenUsage={handleSidebarOpenUsage}
            onOpenReleaseHighlights={updateExperience.openReleaseHighlightsFromAbout}
            resolveReleaseHighlightsLabel={updateExperience.resolveReleaseHighlightsLabel}
            onRender={onChatPerfProfiler}
          />
        ) : chatView === 'assistants' ? (
          <div key="center" className={centerPageClass}>
            {centerPageTopStrip}
            <Suspense fallback={null}>
              <AssistantCenter
                skills={availableSkills}
                currentAssistantId={currentAssistantId}
                onStartAssistantChat={(assistant) => void handleStartAssistantChat(assistant)}
                onStartBuilder={() => void handleStartBuilderChat()}
                onApplyAssistant={currentConversation ? (assistantId) => void handleApplyAssistant(assistantId) : undefined}
              />
            </Suspense>
          </div>
        ) : chatView === 'knowledge' ? (
          <div key="center" className={centerPageClass}>
            {centerPageTopStrip}
            <Suspense fallback={null}>
              <KnowledgeCenter />
            </Suspense>
          </div>
        ) : chatView === 'media' ? (
          <div key="center" className={worksPageClass}>
            {centerPageTopStrip}
            <Suspense fallback={null}>
              <MediaStation onOpenSettings={handleOpenChatSettings} />
            </Suspense>
          </div>
        ) : chatView === 'extensions' || chatView === 'reading' ? (
          <div key="center" className="chat-center-page relative flex min-h-0 min-w-0 flex-1 flex-col">
            <ExtensionCenter heading={<PluginCenterHeading value="extensions" onChange={handleSidebarOpenExtensionsItem} />} id={extensionId} onOpen={id => handleSidebarOpenExtensionsItem(`extension:${id}`)} host={{
              headerControls: usesNativeTitlebar && sidebarCollapsed ? (
                <div className={`chat-titlebar-row ${chatTitlebarRowClass} ${chatTitlebarMacInsetClass} chat-titlebar-row--collapsed-mac`} data-tauri-drag-region>
                  <ChatTitlebarActions
                    sidebarExpanded={false}
                    onToggleSidebar={() => setSidebarCollapsedPersisted(false)}
                    onNewConversation={() => void handleNewConversation()}
                  />
                </div>
              ) : undefined,
              inputBarProps,
              messageListProps,
              onCreateConversation: createExtensionConversation,
              onActivateConversation: activateExtensionConversation,
              onSend: sendExtensionMessage,
              selectedModel: { providerId: activeProviderId, model: activeModel },
              modelControls: <ModelSelector portal currentProviderId={activeProviderId} currentModel={activeModel} onModelChange={handleModelChange} />,
            }} />
          </div>
        ) : chatView === 'notes' ? (
          <div key="center" className={centerPageClass}>
            {centerPageTopStrip}
            <Suspense fallback={null}>
              <NotesCenter />
            </Suspense>
          </div>
        ) : chatView === 'schedules' || chatView === 'automations' ? (
          <div key="center" className={centerPageClass}>
            {centerPageTopStrip}
            <Suspense fallback={null}>
              <TasksCenter
                tab={chatView}
                onOpenConversation={handleSidebarSelectConversation}
                onNewProjectChat={handleSidebarSelectProject}
                workspaceRefreshKey={workspaceRefreshKey}
                activeConversationIds={generatingConversationIds}
                waitingConversations={interactionSnapshot.waitingConversations}
                registerLeaveGuard={registerTasksLeaveGuard}
                onCreateByChat={handleCreateTaskByChat}
                titlebarHost={usesNativeTitlebar ? null : automationToolbarHost}
              />
            </Suspense>
          </div>
        ) : conversationOccupied ? (
          <PopoutOccupiedPlaceholder
            lang={uiLang}
            onFocus={() => {
              if (currentConversation?.id) void chatApi.focusConversationPopout(currentConversation.id)
            }}
            onDock={() => {
              if (currentConversation?.id) void handleDockConversationPopout(currentConversation.id)
            }}
            sidebarCollapsed={sidebarCollapsed}
            titlebarControls={conversationTitlebarControls}
            onToggleSidebar={handleTitlebarToggleSidebar}
            onNewConversation={handleTitlebarNewConversation}
          />
        ) : (
          <ChatConversationPane
            titlebarControls={conversationTitlebarControls}
            usesNativeTitlebar={usesNativeTitlebar}
            sidebarCollapsed={sidebarCollapsed}
            titlebarRowClass={chatTitlebarRowClass}
            titlebarMacInsetClass={chatTitlebarMacInsetClass}
            onToggleSidebar={handleTitlebarToggleSidebar}
            onNewConversation={handleTitlebarNewConversation}
            protocolVersionMismatch={protocolVersionMismatch}
            showEmptyHero={showEmptyHero}
            externalAgentId={usesExternalRuntime ? activeAgentRuntime.externalAgentId : null}
            currentAssistantName={currentAssistantSnapshot?.name ?? null}
            selectedProjectName={selectedProject?.name ?? null}
            selectedSetName={selectedSet?.name ?? null}
            inputBarProps={inputBarProps}
            messageListProps={messageListProps}
            hookWarning={hookWarning}
            currentConversationId={currentConversation?.id ?? null}
            currentConversation={currentConversation}
            onReloadConversation={(id) => { void reloadConversation(id) }}
            onDismissHookWarning={handleDismissHookWarning}
            importedHistoryStale={importedHistoryStale}
            pendingSlot={resuming ? null : pendingSlot}
            goalSlot={!resuming && visibleGoal ? (
              <GoalCard
                goal={visibleGoal}
                onEdit={handleEditGoal}
                onPause={handlePauseGoal}
                onResume={handleResumeGoal}
                onCancel={handleCancelGoal}
              />
            ) : null}
            queuedMessages={resuming ? [] : currentQueuedMessages}
            canInsertQueuedMessage={canSteerCurrentConversation || !currentConversation || !generatingConversationIds.has(currentConversation.id)}
            onInsertQueuedMessage={handleInsertQueuedMessage}
            onRemoveQueuedMessage={handleRemoveQueuedMessage}
            onRestoreQueuedMessage={handleRestoreQueuedMessage}
            lang={uiLang}
            imageViewerItem={activeImageViewerItem}
            imageViewerToolbarInTitlebar={!usesNativeTitlebar}
            imageViewerToolbarHost={usesNativeTitlebar ? null : imageViewerToolbarHost}
            onCloseImageViewer={handleCloseImageViewer}
            onRender={onChatPerfProfiler}
          />
        )}
        </ChatRouteKeepAlive>
        {dockMounted && (
          <div className="contents">
            <RightDock
              open={showConversationDock && dockOpen}
              toolbarInTitlebar={!usesNativeTitlebar}
              toolbarHost={usesNativeTitlebar ? null : dockToolbarHost}
              width={dock.width}
              activeTab={dock.tab}
              openTabRequest={dock.openTabRequest}
              workdir={dockWorkdir}
              lang={uiLang}
              botId={activeBotId}
              onBotUpdated={() => {
                refreshSidebar()
                if (currentConversationIdRef.current) {
                  void reloadConversation(currentConversationIdRef.current)
                }
              }}
              onBotDeleted={() => {
                handleSidebarConversationDeleted()
                refreshSidebar()
              }}
              conversationId={currentConversation?.id ?? null}
              conversationMessages={currentConversation?.messages}
              externalAgentId={usesExternalRuntime ? activeAgentRuntime.externalAgentId ?? undefined : undefined}
              treeExpanded={dock.treeExpanded}
              revealRequest={dock.reveal}
              previewRequest={dock.preview}
              sideAskRequest={dock.sideAsk}
              onSideAskRequestHandled={dock.onSideAskRequestHandled}
              sideAskProviderId={activeProviderId}
              sideAskModel={activeModel}
              conversationTitle={currentConversation?.title}
              subagent={dock.subagent.selection}
              onBackFromSubagent={dock.subagent.close}
              onOpenConversation={handleSidebarSelectConversation}
              onSendPrompt={handleSendInteractivePrompt}
              onToggleTab={dock.setTab}
              onOpenTabRequestHandled={dock.onOpenTabRequestHandled}
              onWidthChange={dock.setWidth}
              onClose={dock.close}
              onTreeExpandedChange={dock.setTreeExpanded}
              onInsertMention={dock.insertMention}
              onRevealInTree={dock.revealInTree}
            />
          </div>
        )}
      </div>
      {popoutNotice && (
        <div className="pointer-events-none absolute bottom-5 left-1/2 z-50 -translate-x-1/2 rounded-lg bg-neutral-900/90 px-3 py-1.5 text-[12px] text-neutral-50 shadow-lg">
          {popoutNotice}
        </div>
      )}
      <audio ref={voiceCall.audioRef} autoPlay className="hidden" />
      {voiceCall.stageOpen && (
        <Suspense fallback={null}>
          <VoiceStage
            lang={uiLang}
            sidebarOffset={sidebarCollapsed || settingsPanelActive ? '0px' : 'var(--chat-sidebar-width, 240px)'}
            onOpenConversation={handleSidebarSelectConversation}
          />
        </Suspense>
      )}
      </div>
    </BotDirectHistoryProvider>
    </VoiceCallContext.Provider>
    </ChatDockTabContext.Provider>
    </Profiler>
    </AsyncQuestionsContext.Provider>
    <UpdateCard
      lang={uiLang}
      suppressed={chatView === 'onboarding' || Boolean(updateExperience.activeHighlight)}
    />
    <ReleaseHighlightsModal
      entry={updateExperience.activeHighlight}
      lang={uiLang}
      onClose={updateExperience.closeHighlightModal}
      onAction={updateExperience.handleHighlightAction}
    />
    <AppDialogHost />
    <PeerThreadViewerDrawer
      lang={uiLang}
      onConnectedToInteract={(_envId, threadId) => {
        void handleSelectConversation(threadId)
      }}
    />
    <ThreadHandoffModal
      open={Boolean(handoffConversationId)}
      conversationId={handoffConversationId}
      conversationTitle={currentConversation?.title}
      lang={uiLang}
      onClose={() => setHandoffConversationId(null)}
      onHandoffCompleted={() => {
        if (handoffConversationId) {
          void reloadConversation(handoffConversationId)
        }
        refreshSidebar()
      }}
    />
    </LangContext.Provider>
  )
}
