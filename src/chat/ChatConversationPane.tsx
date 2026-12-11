import { lazy, memo, Profiler, Suspense, useEffect, useRef, useState, type ProfilerOnRenderCallback, type ReactNode } from 'react'
import { TriangleAlert, X } from 'lucide-react'
import { BotDirectHistorySurface, BotDirectHistoryTitlebar } from './bots/BotDirectHistory'
import { ChatImageViewer } from './ChatImageViewer'
import { ConversationLoadingState } from './ConversationLoadingState'
import { DelegationOrigin } from './DelegationConversationStatus'
import { ChatTitlebarActions } from './ChatTitlebarActions'
import { useConversationTransition } from './conversationTransitionStore'
import { useStreamCoarse } from './streamingStore'
import { useBackgroundTaskWait } from './useBackgroundTaskWait'
import { InputBar, type InputBarProps } from './InputBar'
import { AgentIcon } from '../components/AgentIcon'
import { KivioBlob, type KivioBlobHandle } from './KivioBlob'
import { useEmptyHeroJab, useEmptyHeroLine } from './emptyHero'
import { TypewriterText } from './TypewriterText'
import { IconButton } from '../components/Button'
import type { QueuedMessage } from './hooks/useMessageQueue'
import type { MessageListProps } from './MessageList'
import type { ChatImageViewerItem } from './imageViewer'
import type { ChatHookPayload } from '../api/tauri'
import type { Lang } from '../components/i18n'
import { i18n } from '../components/i18n'
import { VoiceComposerOrb } from './voice/VoiceTrigger'
import { isRemoteWebSession } from '../api/remoteBridge'
import { supportsNativeVoiceHelper, useEnvironmentRuntimeSnapshot } from '../environment-runtime/public/index'
import { ConversationHandoffBanner } from './ThreadHandoffModal'
import type { Conversation } from './types'
import { scheduleIdleTask } from './idleTask'

let warmedTimeline: typeof import('./MessageList').MessageList | undefined
const loadTimeline = () => import('./MessageList').then(module => {
  warmedTimeline = module.MessageList
  return { default: module.MessageList }
})
const LazyTimeline = lazy(loadTimeline)

function MessageList(props: MessageListProps) {
  // React.lazy suspends once even when the idle import has already resolved.
  // Choose once per mount so a completed import can't remount an active list.
  const [Timeline] = useState(() => warmedTimeline ?? LazyTimeline)
  return <Timeline {...props} />
}

function MessageListLoading() {
  return (
    <div className="chat-content-inset chat-themed-surface flex flex-1 items-center justify-center">
      <div className="h-5 w-5 animate-spin rounded-full border-2 border-neutral-300 border-t-neutral-800 dark:border-t-neutral-200" />
    </div>
  )
}

function EmptyHeroHeading({
  externalAgentId,
  lang,
  assistantName,
  projectName,
  setName,
  seed,
  active,
}: {
  externalAgentId?: string | null
  lang: Lang
  assistantName: string | null
  projectName: string | null
  setName: string | null
  seed: string | null
  active: boolean
}) {
  const blobRef = useRef<KivioBlobHandle>(null)
  const [enteredOnce, setEnteredOnce] = useState(false)
  const { jab, onPoke } = useEmptyHeroJab(lang)
  const greeting = useEmptyHeroLine({
    lang,
    assistantName,
    projectName,
    setName,
    seed,
    active: active && !jab,
  })
  const text = jab ?? greeting
  return (
    <div
      className={`${enteredOnce ? '' : 'chat-motion-fade-up '}chat-empty-hero-heading`}
      onAnimationEnd={() => setEnteredOnce(true)}
    >
      {externalAgentId ? (
        <button type="button" className="flex size-14 shrink-0 cursor-pointer items-center justify-center" onClick={onPoke} aria-label={externalAgentId}>
          <AgentIcon id={externalAgentId} size={36} />
        </button>
      ) : (
        <KivioBlob ref={blobRef} size={56} mood="idle" onPoke={onPoke} />
      )}
      <h2
        className="chat-empty-hero-title cursor-pointer select-none"
        onPointerDown={(event) => {
          if (event.button !== 0) return
          event.preventDefault()
          if (blobRef.current) blobRef.current.pokeAt(event.clientX)
          else onPoke()
        }}
      >
        <TypewriterText text={text} active={active} />
      </h2>
    </div>
  )
}

export interface ChatConversationPaneProps {
  titlebarControls: ReactNode
  usesNativeTitlebar: boolean
  sidebarCollapsed: boolean
  titlebarRowClass: string
  titlebarMacInsetClass: string
  onToggleSidebar: () => void
  onNewConversation: () => void
  protocolVersionMismatch: boolean
  showEmptyHero: boolean
  externalAgentId?: string | null
  currentAssistantName: string | null
  selectedProjectName: string | null
  selectedSetName: string | null
  inputBarProps: InputBarProps
  messageListProps: MessageListProps
  hookWarning: ChatHookPayload | null
  currentConversationId: string | null
  currentConversation?: Pick<Conversation, 'id' | 'title' | 'moved_to' | 'movedTo' | 'link_origin' | 'linkOrigin'> | null
  onReloadConversation?: (conversationId: string) => void
  onDismissHookWarning: () => void
  importedHistoryStale: boolean
  pendingSlot: ReactNode
  goalSlot?: ReactNode
  queuedMessages: QueuedMessage[]
  canInsertQueuedMessage: boolean
  onInsertQueuedMessage: (id: string) => void
  onRemoveQueuedMessage: (id: string) => void
  onRestoreQueuedMessage: (messageId: string) => void
  lang: Lang
  imageViewerItem: ChatImageViewerItem | null
  imageViewerToolbarInTitlebar?: boolean
  imageViewerToolbarHost?: HTMLDivElement | null
  onCloseImageViewer: () => void
  onRender: ProfilerOnRenderCallback
}

/**
 * 会话主区的完整渲染边界。
 *
 * Chat 只负责状态和路由协调；正文、空态、消息列表、审批槽和输入栏都在这里。
 * 侧栏/设置切换不再让 Chat.tsx 直接重建这段巨型 JSX。
 */
export const ChatConversationPane = memo(function ChatConversationPane({
  titlebarControls,
  usesNativeTitlebar,
  sidebarCollapsed,
  titlebarRowClass,
  titlebarMacInsetClass,
  onToggleSidebar,
  onNewConversation,
  protocolVersionMismatch,
  showEmptyHero,
  externalAgentId,
  currentAssistantName,
  selectedProjectName,
  selectedSetName,
  inputBarProps,
  messageListProps,
  hookWarning,
  currentConversationId,
  currentConversation = null,
  onReloadConversation,
  onDismissHookWarning,
  importedHistoryStale,
  pendingSlot,
  goalSlot,
  queuedMessages,
  canInsertQueuedMessage,
  onInsertQueuedMessage,
  onRemoveQueuedMessage,
  onRestoreQueuedMessage,
  lang,
  imageViewerItem,
  imageViewerToolbarInTitlebar = false,
  imageViewerToolbarHost = null,
  onCloseImageViewer,
  onRender,
}: ChatConversationPaneProps) {
  const transition = useConversationTransition()
  useEffect(() => scheduleIdleTask(() => { void loadTimeline() }, 400), [])
  const [heroComposerEntered, setHeroComposerEntered] = useState(false)
  // 目标会话的数据到达前才遮挡；到达后同一个 MessageList 直接换内容，不再铺底色等排版稳定。
  const awaitingConversation = transition.loading && transition.targetConversationId !== currentConversationId
  const { streaming, streamFrozen } = useStreamCoarse()
  const stopBackgroundWait = useBackgroundTaskWait(streaming || streamFrozen || awaitingConversation ? null : currentConversationId, lang)
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()
  const activeEntry = runtimeSnapshot.entries.find(
    (entry) => entry.target.environmentId === runtimeSnapshot.activeEnvironmentId,
  )
  const canUseNativeVoiceHelper =
    !isRemoteWebSession() &&
    supportsNativeVoiceHelper(activeEntry?.target)
  const isMovedReadOnly = Boolean(currentConversation?.moved_to ?? currentConversation?.movedTo)
  const effectiveInputBarProps = isMovedReadOnly
    ? { ...inputBarProps, disabled: true }
    : inputBarProps
  return (
    <div className="chat-motion-pane-in chat-main-pane relative flex min-w-0 flex-1 flex-col">
      {usesNativeTitlebar && (
        <header
          className={`chat-titlebar-row ${titlebarRowClass} min-w-0 gap-2 ${
            sidebarCollapsed
              ? `${titlebarMacInsetClass} chat-titlebar-row--collapsed-mac pr-3`
              /* 右缩进与收起态和 Dock 工具栏一致（pr-3），Dock 开合按钮在各状态下位置不跳。 */
              : 'pl-6 pr-3'
          }`}
          data-tauri-drag-region
        >
          {sidebarCollapsed && (
            <ChatTitlebarActions
              sidebarExpanded={false}
              onToggleSidebar={onToggleSidebar}
              onNewConversation={onNewConversation}
            />
          )}
          <BotDirectHistoryTitlebar>{titlebarControls}</BotDirectHistoryTitlebar>
        </header>
      )}

      {protocolVersionMismatch && (
        <div
          className="flex shrink-0 items-center gap-2 border-y border-amber-200 bg-amber-50 px-4 py-2 text-xs font-medium text-amber-900 dark:border-amber-400/20 dark:bg-amber-400/10 dark:text-amber-100"
          role="alert"
        >
          <TriangleAlert className="shrink-0" size={15} aria-hidden="true" />
          <span>组件版本不一致，请重启 Kivio</span>
        </div>
      )}

      <BotDirectHistorySurface>
        <DelegationOrigin conversationId={awaitingConversation ? null : currentConversationId} lang={lang}
          onOpenConversation={messageListProps.onOpenConversation} />
        <ConversationHandoffBanner
          conversation={awaitingConversation ? null : currentConversation}
          lang={lang}
          onJumpToRemoteThread={(_envId, threadId) => {
            messageListProps.onOpenConversation?.(threadId)
          }}
          onConversationAdopted={(id) => {
            onReloadConversation?.(id)
          }}
        />
        {showEmptyHero ? (
          <div data-momo-region className="chat-content-inset chat-empty-hero custom-scrollbar flex flex-1 flex-col items-center px-6 pb-10">
            <div className="chat-empty-hero-stack relative z-10 w-full max-w-4xl">
              <EmptyHeroHeading
                externalAgentId={externalAgentId}
                lang={lang}
                assistantName={currentAssistantName}
                projectName={selectedProjectName}
                setName={selectedSetName}
                seed={currentConversationId}
                active={showEmptyHero}
              />
              <div
                className={heroComposerEntered ? undefined : 'chat-motion-fade-up'}
                style={heroComposerEntered ? undefined : { ['--chat-motion-delay' as string]: '120ms' }}
                onAnimationEnd={() => setHeroComposerEntered(true)}
              >
                <InputBar {...inputBarProps} goalSlot={goalSlot} layout="inline" />
              </div>
            </div>
          </div>
        ) : (
          <>
            {hookWarning && hookWarning.conversationId === currentConversationId && (
              <div className="chat-content-inset flex items-start gap-2 px-4 pt-2">
                <div className="flex min-w-0 flex-1 items-start gap-2 rounded-md bg-amber-50 px-2.5 py-1.5 text-[11px] leading-4 text-amber-700 dark:bg-amber-400/10 dark:text-amber-200">
                  <span className="min-w-0 flex-1">
                    {i18n[lang].chatHookFailed
                      .replace('{name}', hookWarning.hookName || hookWarning.event)
                      .replace('{event}', hookWarning.event)}
                    {` — ${hookWarning.message}`}
                  </span>
                  <IconButton
                    size="xs"
                    variant="ghost"
                    label={i18n[lang].chatHookDismiss}
                    onClick={onDismissHookWarning}
                  >
                    <X size={12} />
                  </IconButton>
                </div>
              </div>
            )}

            {importedHistoryStale && (
              <div className="chat-content-inset flex justify-center px-4 pt-2">
                <span
                  className="inline-flex max-w-full items-center gap-1 rounded-full bg-amber-100 px-2.5 py-1 text-[11px] text-amber-700 dark:bg-amber-500/15 dark:text-amber-400"
                  title="这条会话在 CLI 那边继续聊过。Kivio 里的历史是导入时的快照，不会自动同步；续聊时 CLI 用的仍是它自己那份完整上下文。"
                >
                  <span className="truncate">这条会话在 CLI 那边有新内容，此处显示的历史不完整</span>
                </span>
              </div>
            )}

            <Suspense fallback={<MessageListLoading />}>
              <Profiler id="MessageList" onRender={onRender}>
                {/* 不按会话 key 重建：切换时复用同一列表，避免整块卸载重挂造成的闪烁。 */}
                <MessageList {...messageListProps} pendingInjections={queuedMessages}
                  canInsertQueuedMessage={canInsertQueuedMessage}
                  onInsertQueuedMessage={onInsertQueuedMessage}
                  onRemoveQueuedMessage={onRemoveQueuedMessage}
                  onRestoreQueuedMessage={onRestoreQueuedMessage}
                  waitingForBackgroundTasks={Boolean(stopBackgroundWait)} />
              </Profiler>
            </Suspense>

            {pendingSlot}

            {canUseNativeVoiceHelper && (
              <VoiceComposerOrb lang={lang} conversationId={currentConversationId} />
            )}
            <InputBar {...effectiveInputBarProps} goalSlot={goalSlot} onStopBackgroundWait={stopBackgroundWait} />
          </>
        )}
        {awaitingConversation && <ConversationLoadingState />}
      </BotDirectHistorySurface>

      {imageViewerItem && (
        <div className="absolute inset-0 z-40 flex flex-col">
          <ChatImageViewer
            item={imageViewerItem}
            onClose={onCloseImageViewer}
            toolbarInTitlebar={imageViewerToolbarInTitlebar}
            toolbarHost={imageViewerToolbarHost}
            usesNativeTitlebar={usesNativeTitlebar}
            sidebarCollapsed={sidebarCollapsed}
            titlebarMacInsetClass={titlebarMacInsetClass}
          />
        </div>
      )}
    </div>
  )
})
