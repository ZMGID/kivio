import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { X } from 'lucide-react'
import { getSettingsCached, subscribeSettings } from '../../api/settingsCache'
import { configureChatProtocolFilter } from '../../api/chatProtocol'
import { ApprovalCard } from '../ApprovalCard'
import { AskUserBlock } from '../AskUserBlock'
import { InputBar } from '../InputBar'
import { DelegationOrigin } from '../DelegationConversationStatus'
import { useStreamCoarse } from '../streamingStore'
import { useBackgroundTaskWait } from '../useBackgroundTaskWait'
import { SubagentSidebar } from '../AgentHub'
import { useDockSubagent } from '../hooks/useDockSubagent'
import { GoalCard } from '../GoalCard'
import { composerGoal } from '../goalPresentation'
import { ChatTitlebar } from '../ChatTitlebar'
import { usesNativeTitlebar } from '../platform'
import { IconButton } from '../../components/Button'
import { i18n, LangContext, type Lang } from '../../components/i18n'
import {
  isClaudePlanApproval,
  isCursorPlanApproval,
  isEnterPlanApproval,
  ordinaryToolApprovalActions,
  PLAN_APPROVAL_ACTIONS,
  toolApprovalTitle,
} from '../toolApproval'
import { getPopoutConversationId } from './popoutRoutes'
import { PopoutTitlebar } from './PopoutTitlebar'
import { usePopoutSession } from './usePopoutSession'
import { AppDialogHost } from '../../components/AppDialog'
import { BotDirectHistoryProvider, BotDirectHistorySurface } from '../bots/BotDirectHistory'

const popoutConversationId = getPopoutConversationId()
if (popoutConversationId) configureChatProtocolFilter(popoutConversationId)

const MessageList = lazy(() => import('../MessageList').then((module) => ({
  default: module.MessageList,
})))

function MessageListLoading() {
  return (
    <div className="chat-themed-surface flex flex-1 items-center justify-center">
      <div className="h-5 w-5 animate-spin rounded-full border-2 border-neutral-300 border-t-neutral-800 dark:border-t-neutral-200" />
    </div>
  )
}

type ChatPopoutProps = {
  onContentReady?: () => void
}

function PopoutPendingSlot({
  session,
}: {
  session: ReturnType<typeof usePopoutSession>
}): ReactNode {
  const {
    pendingToolConfirm,
    pendingSessionConsent,
    pendingUserPrompt,
    pendingUserPromptRecord,
    userPromptDraft,
    toolConfirmError,
    sessionConsentError,
    toolConfirmSubmitting,
    sessionConsentSubmitting,
    resolveToolConfirm,
    resolveSessionConsent,
    dismissUserPrompt,
  } = session
  if (!pendingToolConfirm && !pendingSessionConsent && !pendingUserPrompt) return null
  return (
    <div className="shrink-0 px-4">
      <div className="mx-auto w-full max-w-4xl">
        {pendingUserPrompt && pendingUserPromptRecord && (
          <AskUserBlock
            variant="docked"
            key={pendingUserPrompt.interactionId}
            toolCall={pendingUserPromptRecord}
            draftStorage={userPromptDraft}
            interactionId={pendingUserPrompt.interactionId}
            onResolved={dismissUserPrompt}
          />
        )}
        {pendingToolConfirm && (
          <ApprovalCard
            key={pendingToolConfirm.interactionId}
            title={toolApprovalTitle(pendingToolConfirm)}
            subtitle={`${pendingToolConfirm.source}${pendingToolConfirm.serverId ? ` · ${pendingToolConfirm.serverId}` : ''}`}
            detail={pendingToolConfirm.argumentsPreview}
            error={toolConfirmError}
            actions={isClaudePlanApproval(pendingToolConfirm)
              ? [
                { label: '拒绝 / 让它改', disabled: toolConfirmSubmitting, onSelect: () => { void resolveToolConfirm(false) } },
                ...PLAN_APPROVAL_ACTIONS.map((action, index) => ({
                  label: action.label,
                  primary: index === PLAN_APPROVAL_ACTIONS.length - 1,
                  disabled: toolConfirmSubmitting,
                  onSelect: () => { void resolveToolConfirm(true, false, action.mode) },
                })),
              ]
              : isCursorPlanApproval(pendingToolConfirm)
                ? [
                  { label: '拒绝 / 让它改', disabled: toolConfirmSubmitting, onSelect: () => { void resolveToolConfirm(false) } },
                  { label: '批准', primary: true, disabled: toolConfirmSubmitting, onSelect: () => { void resolveToolConfirm(true) } },
                ]
              : isEnterPlanApproval(pendingToolConfirm)
                ? [
                  { label: '不用，直接做', disabled: toolConfirmSubmitting, onSelect: () => { void resolveToolConfirm(false) } },
                  { label: '进入计划模式', primary: true, disabled: toolConfirmSubmitting, onSelect: () => { void resolveToolConfirm(true) } },
                ]
                : ordinaryToolApprovalActions(pendingToolConfirm, toolConfirmSubmitting, resolveToolConfirm)}
          />
        )}
        {pendingSessionConsent && (
          <ApprovalCard
            title="允许本次会话使用文件和命令工具？"
            error={sessionConsentError}
            actions={[
              { label: '拒绝', disabled: sessionConsentSubmitting, onSelect: () => { void resolveSessionConsent(false) } },
              { label: '允许本次会话', primary: true, disabled: sessionConsentSubmitting, onSelect: () => { void resolveSessionConsent(true) } },
            ]}
          />
        )}
      </div>
    </div>
  )
}

function ChatPopoutBody({
  conversationId,
  lang,
}: {
  conversationId: string
  lang: Lang
}) {
  const session = usePopoutSession(conversationId, lang)
  const { streaming, streamFrozen } = useStreamCoarse()
  const stopBackgroundWait = useBackgroundTaskWait(streaming || streamFrozen || !session.conversation ? null : conversationId, lang)
  const subagent = useDockSubagent(conversationId)
  const visibleGoal = composerGoal(session.conversation?.goal_state ?? session.conversation?.goalState,
    session.conversation?.messages ?? [])
  const titlebar = (
    <PopoutTitlebar
      conversation={session.conversation}
      runtime={session.runtime}
      externalAgent={session.externalAgent}
      usesExternalRuntime={session.usesExternalRuntime}
      approvalPolicy={session.approvalPolicy}
      onRuntimeChange={session.handleRuntimeChange}
      onModelChange={session.handleModelChange}
      onExternalModelChange={session.handleExternalModelChange}
      onThinkingLevelChange={session.handleThinkingLevelChange}
      onApprovalPolicyChange={session.handleApprovalPolicyChange}
      onSandboxChange={session.handleSandboxChange}
      busy={Boolean(session.inputBarProps.disabled)}
      workdir={session.workdir}
      projectName={session.projectName}
      onOpenConversation={session.messageListProps.onOpenConversation}
      historyBranches={session.conversation && !session.usesExternalRuntime ? {
        revision: session.conversation.revision,
        disabled: Boolean(session.inputBarProps.disabled),
        onSwitch: session.handleSwitchBranch,
      } : null}
      lang={lang}
    />
  )
  const pane = session.loadError ? (
    <div className="flex min-h-0 flex-1 items-center justify-center px-6 text-center text-[13px] text-neutral-500">
      {session.loadError}
    </div>
  ) : (
    <>
      <DelegationOrigin conversationId={session.conversation ? conversationId : null} lang={lang}
        onOpenConversation={session.messageListProps.onOpenConversation} />
      {session.streamError && (
        <div className="shrink-0 px-4 pt-2 text-center text-[12px] text-danger">
          {session.streamError}
        </div>
      )}
      {session.hookWarning && (
        <div className="flex items-start gap-2 px-4 pt-2">
          <div className="flex min-w-0 flex-1 items-start gap-2 rounded-md bg-amber-50 px-2.5 py-1.5 text-[11px] leading-4 text-amber-700 dark:bg-amber-400/10 dark:text-amber-200">
            <span className="min-w-0 flex-1">
              {i18n[lang].chatHookFailed
                .replace('{name}', session.hookWarning.hookName || session.hookWarning.event)
                .replace('{event}', session.hookWarning.event)}
              {` — ${session.hookWarning.message}`}
            </span>
            <IconButton
              size="xs"
              variant="ghost"
              label={i18n[lang].chatHookDismiss}
              onClick={session.dismissHookWarning}
            >
              <X size={12} />
            </IconButton>
          </div>
        </div>
      )}
      <Suspense fallback={<MessageListLoading />}>
        <MessageList key={conversationId} {...session.messageListProps} waitingForBackgroundTasks={Boolean(stopBackgroundWait)} />
      </Suspense>
      <PopoutPendingSlot session={session} />
      <InputBar {...session.inputBarProps} onStopBackgroundWait={stopBackgroundWait}
        goalSlot={visibleGoal && (
          <GoalCard
            goal={visibleGoal}
            onEdit={session.editGoal}
            onPause={session.pauseGoal}
            onResume={session.resumeGoal}
            onCancel={session.cancelGoal}
          />
        )} />
    </>
  )

  return (
    <BotDirectHistoryProvider botId={session.conversation?.bot_id ?? session.conversation?.botId ?? null} conversationId={conversationId}
      onOpenTopic={session.messageListProps.onOpenConversation}>
    <div className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}>
      {!usesNativeTitlebar && titlebar}
      <div className="flex min-h-0 w-full flex-1">
        <div className="chat-motion-pane-in chat-main-pane chat-main-pane--lone relative flex min-w-0 flex-1 flex-col">
          {usesNativeTitlebar && titlebar}
          <BotDirectHistorySurface>{pane}</BotDirectHistorySurface>
        </div>
        {subagent.selection && <aside className="flex min-h-0 w-[min(48%,24rem)] shrink-0 flex-col border-l border-[var(--color-border)]">
          <SubagentSidebar key={subagent.selection.agentId} target={subagent.selection} conversationTitle={session.conversation?.title} onBack={subagent.close} />
        </aside>}
      </div>
    </div>
    </BotDirectHistoryProvider>
  )
}

export default function ChatPopout({ onContentReady }: ChatPopoutProps) {
  const [lang, setLang] = useState<Lang>('zh')
  const readyRef = useRef(false)

  useLayoutEffect(() => {
    if (popoutConversationId) configureChatProtocolFilter(popoutConversationId)
  }, [])

  useLayoutEffect(() => {
    if (readyRef.current) return
    readyRef.current = true
    onContentReady?.()
  }, [onContentReady])

  useEffect(() => {
    void getSettingsCached().then((settings) => {
      setLang((settings.settingsLanguage as Lang) || 'zh')
    }).catch(() => {})
    return subscribeSettings((next) => {
      setLang((next.settingsLanguage as Lang) || 'zh')
    })
  }, [])

  if (!popoutConversationId) {
    return (
      <div className={`chat-window-shell${usesNativeTitlebar ? ' chat-window-shell--native-titlebar' : ''}`}>
        {!usesNativeTitlebar && (
          <ChatTitlebar
            hideNav
            sidebarExpanded={false}
            onToggleSidebar={() => {}}
            onNewConversation={() => {}}
          />
        )}
        <div className="flex min-h-0 w-full flex-1">
          <div className="chat-main-pane chat-main-pane--lone relative flex min-w-0 flex-1 flex-col">
            <div className="flex flex-1 items-center justify-center px-6 text-center text-[13px] text-neutral-500">
              无法打开独立对话窗口：缺少对话 id
            </div>
          </div>
        </div>
      </div>
    )
  }

  return (
    <LangContext.Provider value={lang}>
      <ChatPopoutBody conversationId={popoutConversationId} lang={lang} />
      <AppDialogHost />
    </LangContext.Provider>
  )
}
