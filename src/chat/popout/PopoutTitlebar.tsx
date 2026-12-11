import { Bot } from 'lucide-react'
import type { ExternalModelChange } from '../externalModelEffort'
import { BotAvatar } from '../bots/BotAvatar'
import { BotDirectHistoryTitlebar } from '../bots/BotDirectHistory'
import { resolveBotByRef, useBotsSnapshot } from '../bots/botsStore'
import { ChatTitlebar } from '../ChatTitlebar'
import { PermissionPicker } from '../PermissionPicker'
import { ExternalCliAccount } from '../ExternalCliAccount'
import { AgentModelPicker } from '../AgentModelPicker'
import { conversationTitleSource, displayConversationTitle } from '../conversationTitle'
import { chatTitlebarMacInsetClass, chatTitlebarRowClass, usesNativeTitlebar } from '../platform'
import { WorkspaceActionsMenu } from '../dock/WorkspaceActionsMenu'
import { ConversationHistoryBranches, type HistoryBranchActions } from '../ConversationHistoryBranches'
import type { Lang } from '../../components/i18n'
import type { AgentRuntimeConfig, Conversation, DetectedExternalAgent, ThinkingLevel } from '../types'

type PopoutTitlebarProps = {
  conversation: Conversation | null
  runtime: AgentRuntimeConfig
  externalAgent?: DetectedExternalAgent
  usesExternalRuntime: boolean
  approvalPolicy: string
  onRuntimeChange: (runtime: AgentRuntimeConfig) => void | Promise<void>
  onModelChange: (providerId: string, model: string) => void | Promise<void>
  onExternalModelChange: ExternalModelChange
  onThinkingLevelChange: (level: ThinkingLevel | null) => void | Promise<void>
  onApprovalPolicyChange: (policy: string) => void | Promise<void>
  onSandboxChange: (value: string) => void | Promise<void>
  busy: boolean
  /** 关联项目且有工作目录时显示工作区面板；弹出窗口始终以浮层打开。 */
  workdir: string
  projectName: string | null
  onOpenConversation?: (id: string) => void
  historyBranches?: HistoryBranchActions | null
  lang: Lang
}

function TitlebarPills({
  conversation,
  runtime,
  externalAgent,
  usesExternalRuntime,
  approvalPolicy,
  onRuntimeChange,
  onModelChange,
  onExternalModelChange,
  onThinkingLevelChange,
  onApprovalPolicyChange,
  onSandboxChange,
  busy,
  workdir,
  projectName,
  onOpenConversation,
  historyBranches,
  lang,
}: PopoutTitlebarProps) {
  const firstUser = conversation?.messages?.find((message) => message.role === 'user')
  const titleFallback = conversationTitleSource(
    firstUser?.content ?? '',
    firstUser?.attachments?.map((attachment) => attachment.name) ?? [],
  )
  const title = displayConversationTitle(conversation?.title, titleFallback) || 'Kivio'
  const providerId = conversation?.provider_id ?? ''
  const model = conversation?.model ?? ''
  const showWorkspace = runtime.kind !== 'chat'
  const botId = conversation?.bot_id ?? conversation?.botId ?? null
  const { bots } = useBotsSnapshot()
  const bot = resolveBotByRef(bots, { id: botId, homeConversationId: conversation?.id ?? null })
  const isBotConversation = Boolean(botId || bot)
  const fallbackBotLabel = lang === 'zh' ? '数字员工' : 'Bot'

  return (
    <>
      <div className="flex min-w-0 items-center gap-1" data-popout-pills>
        {isBotConversation ? (
          bot ? (
            <div
              data-bot-titlebar-pill
              className="inline-flex h-8 min-w-0 shrink items-center gap-2 px-1 text-[var(--text)]"
              data-tauri-drag-region
              title={bot.soulSummary ? `${bot.name} — ${bot.soulSummary}` : bot.name}
            >
              <BotAvatar avatar={bot.avatar} color={bot.color} size={22} paused={bot.paused} />
              <span className="max-w-[200px] truncate text-[14px] font-medium tracking-[-0.01em] text-[var(--text)]">
                {bot.name}
              </span>
              {bot.paused && (
                <span className="shrink-0 text-[11px] font-normal text-[var(--text-muted)]">
                  {lang === 'zh' ? '已暂停' : 'Paused'}
                </span>
              )}
            </div>
          ) : (
            <div
              data-bot-titlebar-pill
              className="inline-flex h-8 min-w-0 shrink items-center gap-2 px-1 text-[var(--text-muted)]"
              data-tauri-drag-region
              title={fallbackBotLabel}
            >
              <Bot size={16} strokeWidth={1.75} className="shrink-0" aria-hidden="true" />
              <span className="max-w-[200px] truncate text-[14px] font-medium tracking-[-0.01em] text-[var(--text)]">
                {fallbackBotLabel}
              </span>
            </div>
          )
        ) : (
          <>
            <div className="min-w-0 max-w-full shrink" data-tauri-drag-region="false">
              <AgentModelPicker
                agentRuntime={runtime}
                conversationId={conversation?.id}
                locked={!!conversation?.runtime_locked}
                busy={busy}
                providerId={providerId}
                model={model}
                thinkingLevel={conversation?.thinking_level ?? conversation?.thinkingLevel ?? null}
                onRuntimeChange={onRuntimeChange}
                onModelChange={onModelChange}
                onExternalModelChange={onExternalModelChange}
                onThinkingLevelChange={onThinkingLevelChange}
              />
            </div>
            <div className="shrink-0" data-tauri-drag-region="false">
              <PermissionPicker
                agentRuntime={runtime}
                externalAgent={externalAgent}
                approvalPolicy={approvalPolicy}
                onApprovalPolicyChange={onApprovalPolicyChange}
                onSandboxChange={onSandboxChange}
                sandboxLocked={busy}
              />
            </div>
            {usesExternalRuntime && (
              <div className="shrink-0" data-tauri-drag-region="false">
                <ExternalCliAccount agent={externalAgent} conversation={conversation} />
              </div>
            )}
          </>
        )}
      </div>
      <div className="min-w-4 flex-1 self-stretch" data-tauri-drag-region />
      {!(bot && title === bot.name) && (
        <div
          data-popout-title
          data-tauri-drag-region
          className="min-w-0 max-w-[42%] shrink truncate px-2 text-right text-[13px] font-medium text-neutral-700"
          title={title}
        >
          {title}
        </div>
      )}
      {!showWorkspace && conversation && historyBranches && (
        <ConversationHistoryBranches conversationId={conversation.id} lang={lang} {...historyBranches} />
      )}
      {showWorkspace && (
        <WorkspaceActionsMenu
          workdir={workdir}
          projectName={projectName}
          conversationId={conversation?.id ?? null}
          conversationMessages={conversation?.messages}
          externalAgentId={runtime.kind === 'external' ? runtime.externalAgentId ?? undefined : undefined}
          dockOpen={false}
          lang={lang}
          inlineAllowed={false}
          onOpenConversation={onOpenConversation}
          historyBranches={historyBranches}
        />
      )}
    </>
  )
}

export function PopoutTitlebar(props: PopoutTitlebarProps) {
  if (!usesNativeTitlebar) {
    return (
      <ChatTitlebar
        sidebarExpanded={false}
        hideNav
        onToggleSidebar={() => {}}
        onNewConversation={() => {}}
      >
        <BotDirectHistoryTitlebar><TitlebarPills {...props} /></BotDirectHistoryTitlebar>
      </ChatTitlebar>
    )
  }

  return (
    <header
      className={`chat-titlebar-row ${chatTitlebarRowClass} min-w-0 gap-2 ${chatTitlebarMacInsetClass} chat-titlebar-row--collapsed-mac pr-3`}
      data-tauri-drag-region
    >
      <BotDirectHistoryTitlebar><TitlebarPills {...props} /></BotDirectHistoryTitlebar>
    </header>
  )
}
