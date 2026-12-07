import { useContext, useEffect, useState } from 'react'
import { AlertCircle, ArrowUpRight, Bot, Clock, GitBranch, GitFork, MessageSquarePlus } from 'lucide-react'
import { api } from '../api/tauri'
import type { BotPeerRequestStatus } from '../api/botContracts'
import { Button } from '../components/Button'
import { useLang, useT } from '../components/i18n'
import { BotDirectReceipt } from './bots/BotDirectHistory'
import { hashPath, isChatPopoutRoute, scheduleHash, setHash } from './chatRoutes'
import { OpenDelegatedConversation } from './delegation'
import {
  BotDirectReplyTargets,
  BotWorkRequestTargets,
  type BotCallReceiptData,
  type BotWorkReplyReceiptData,
  type McpActionReceiptData,
  type ScheduleReceiptData,
  type ScheduleReceiptPhase,
  type ScheduleTimelineAction,
} from './mcpActionReceipts'
import { BotAvatar } from './bots/BotAvatar'
import { resolveBotByRef, useBotsSnapshot } from './bots/botsStore'
import { useScheduledTaskLookup } from './scheduledTasks/useScheduledTasks'
import './AgentHub.css'

export function ScheduledTasksLink({ taskId }: { taskId?: string } = {}) {
  const zh = useLang() === 'zh'
  if (isChatPopoutRoute(hashPath())) return null
  return (
    <Button size="sm" variant="ghost" onClick={() => setHash(taskId ? scheduleHash(taskId) : '#chat/schedules')}>
      <ArrowUpRight size={14} aria-hidden />{zh ? '查看定时任务' : 'View scheduled tasks'}
    </Button>
  )
}

const RUNNING_SCHEDULE_LABELS: Record<ScheduleTimelineAction, [string, string]> = {
  create: ['正在创建定时任务', 'Scheduling a task'],
  pause: ['正在暂停定时任务', 'Pausing scheduled task'],
  resume: ['正在恢复定时任务', 'Resuming scheduled task'],
  update: ['正在更新定时任务', 'Updating scheduled task'],
  delete: ['正在删除定时任务', 'Deleting scheduled task'],
  run_now: ['正在运行定时任务', 'Running scheduled task'],
  webhook_enable: ['正在启用定时任务 Webhook', 'Enabling scheduled task webhook'],
  webhook_disable: ['正在停用定时任务 Webhook', 'Revoking scheduled task webhook'],
  manage: ['正在管理定时任务', 'Managing scheduled tasks'],
}

const CONFIRMED_SCHEDULE_LABELS: Record<ScheduleTimelineAction, [string, string]> = {
  create: ['已创建定时任务', 'Scheduled task created'],
  pause: ['已暂停定时任务', 'Scheduled task paused'],
  resume: ['已恢复定时任务', 'Scheduled task resumed'],
  update: ['已更新定时任务', 'Scheduled task updated'],
  delete: ['已删除定时任务', 'Scheduled task deleted'],
  run_now: ['已请求运行定时任务', 'Scheduled task run requested'],
  webhook_enable: ['已启用定时任务 Webhook', 'Scheduled task webhook enabled'],
  webhook_disable: ['已停用定时任务 Webhook', 'Scheduled task webhook revoked'],
  manage: ['已更新定时任务', 'Scheduled task updated'],
}

const UNCONFIRMED_SCHEDULE_LABELS: Record<ScheduleTimelineAction, [string, string]> = {
  create: ['创建定时任务 · 调用已结束', 'Create scheduled task · Call completed'],
  pause: ['暂停定时任务 · 调用已结束', 'Pause scheduled task · Call completed'],
  resume: ['恢复定时任务 · 调用已结束', 'Resume scheduled task · Call completed'],
  update: ['更新定时任务 · 调用已结束', 'Update scheduled task · Call completed'],
  delete: ['删除定时任务 · 调用已结束', 'Delete scheduled task · Call completed'],
  run_now: ['运行定时任务 · 调用已结束', 'Run scheduled task · Call completed'],
  webhook_enable: ['启用定时任务 Webhook · 调用已结束', 'Enable scheduled task webhook · Call completed'],
  webhook_disable: ['停用定时任务 Webhook · 调用已结束', 'Revoke scheduled task webhook · Call completed'],
  manage: ['管理定时任务 · 调用已结束', 'Manage scheduled tasks · Call completed'],
}

const FAILED_SCHEDULE_LABELS: Record<ScheduleTimelineAction, [string, string]> = {
  create: ['创建定时任务失败', 'Create scheduled task · Failed'],
  pause: ['暂停定时任务失败', 'Pause scheduled task · Failed'],
  resume: ['恢复定时任务失败', 'Resume scheduled task · Failed'],
  update: ['更新定时任务失败', 'Update scheduled task · Failed'],
  delete: ['删除定时任务失败', 'Delete scheduled task · Failed'],
  run_now: ['运行定时任务失败', 'Run scheduled task · Failed'],
  webhook_enable: ['启用定时任务 Webhook 失败', 'Enable scheduled task webhook · Failed'],
  webhook_disable: ['停用定时任务 Webhook 失败', 'Revoke scheduled task webhook · Failed'],
  manage: ['管理定时任务失败', 'Manage scheduled tasks · Failed'],
}

const CANCELLED_SCHEDULE_LABELS: Record<ScheduleTimelineAction, [string, string]> = {
  create: ['已取消创建定时任务', 'Create scheduled task · Cancelled'],
  pause: ['已取消暂停定时任务', 'Pause scheduled task · Cancelled'],
  resume: ['已取消恢复定时任务', 'Resume scheduled task · Cancelled'],
  update: ['已取消更新定时任务', 'Update scheduled task · Cancelled'],
  delete: ['已取消删除定时任务', 'Delete scheduled task · Cancelled'],
  run_now: ['定时任务运行已跳过', 'Scheduled task run skipped'],
  webhook_enable: ['已取消启用定时任务 Webhook', 'Enable scheduled task webhook · Cancelled'],
  webhook_disable: ['已取消停用定时任务 Webhook', 'Revoke scheduled task webhook · Cancelled'],
  manage: ['已取消管理定时任务', 'Manage scheduled tasks · Cancelled'],
}

function schedulePhaseLabel(
  action: ScheduleTimelineAction,
  phase: ScheduleReceiptPhase,
  runStatus: string | undefined,
  zh: boolean,
): string {
  const index = zh ? 0 : 1
  if (phase === 'running') return RUNNING_SCHEDULE_LABELS[action][index]
  if (phase === 'failed') return FAILED_SCHEDULE_LABELS[action][index]
  if (phase === 'cancelled') {
    if (action === 'run_now' && runStatus === 'interrupted') {
      return zh ? '定时任务运行已中断' : 'Scheduled task run interrupted'
    }
    return CANCELLED_SCHEDULE_LABELS[action][index]
  }
  if (phase === 'unconfirmed') return UNCONFIRMED_SCHEDULE_LABELS[action][index]
  if (action === 'run_now') {
    if (runStatus === 'running') return RUNNING_SCHEDULE_LABELS.run_now[index]
    if (runStatus === 'succeeded') return zh ? '已运行定时任务' : 'Scheduled task run completed'
  }
  return CONFIRMED_SCHEDULE_LABELS[action][index]
}

function ScheduleTimelineNotice({ receipt }: { receipt: ScheduleReceiptData }) {
  const zh = useLang() === 'zh'
  const t = useT()
  const [errorExpanded, setErrorExpanded] = useState(false)
  const needsLookup = Boolean(receipt.taskId && (!receipt.title || receipt.action === 'run_now'))
  const { task, liveRun, settledRun } = useScheduledTaskLookup(needsLookup, receipt.taskId, receipt.runId)

  let effectivePhase: ScheduleReceiptPhase = receipt.phase
  let effectiveRunStatus = receipt.runStatus
  let effectiveError = receipt.error

  if (receipt.action === 'run_now' && receipt.phase === 'confirmed') {
    if (receipt.runId && liveRun?.id === receipt.runId) {
      effectiveRunStatus = liveRun.status
    } else if (receipt.runId && settledRun?.id === receipt.runId) {
      effectiveRunStatus = settledRun.status
      if (settledRun.status === 'failed') {
        effectivePhase = 'failed'
        effectiveError = settledRun.error ?? effectiveError
      } else if (settledRun.status === 'skipped' || settledRun.status === 'interrupted') {
        effectivePhase = 'cancelled'
        effectiveError = settledRun.error ?? effectiveError
      }
    }
  }

  const isRunning = effectivePhase === 'running' || (receipt.action === 'run_now' && effectivePhase === 'confirmed' && effectiveRunStatus === 'running')
  const isFailed = effectivePhase === 'failed'
  const actionLabel = schedulePhaseLabel(receipt.action, effectivePhase, effectiveRunStatus, zh)
  const displayTitle = receipt.title || task?.name || receipt.fallbackTarget || ''
  const tooltipParts = [
    actionLabel,
    displayTitle,
    receipt.nextRunAt ? `${t.chatSchedulesNextRun} ${receipt.nextRunAt}` : '',
  ].filter(Boolean)
  const tooltip = tooltipParts.join(' · ')
  const inPopout = isChatPopoutRoute(hashPath())
  const canNavigate = !inPopout
    && !isRunning
    && !isFailed
    && effectivePhase !== 'cancelled'
    && receipt.action !== 'delete'

  const content = displayTitle ? (
    <>
      <span className={`shrink-0${isRunning ? ' chat-motion-tool-shimmer' : ''}`}>{actionLabel}</span>
      <span className="kv-timeline-notice-entity">
        {isFailed
          ? <AlertCircle size={13} strokeWidth={1.85} className="shrink-0" aria-hidden="true" />
          : <Clock size={13} strokeWidth={1.75} className="shrink-0" aria-hidden="true" />}
        <span className="kv-timeline-notice-name">{displayTitle}</span>
      </span>
    </>
  ) : (
    <>
      {isFailed
        ? <AlertCircle size={13} strokeWidth={1.85} className="shrink-0" aria-hidden="true" />
        : <Clock size={13} strokeWidth={1.75} className="shrink-0" aria-hidden="true" />}
      <span className={`min-w-0 truncate${isRunning ? ' chat-motion-tool-shimmer' : ''}`}>{actionLabel}</span>
    </>
  )

  const longError = Boolean(effectiveError && (effectiveError.length > 180 || effectiveError.includes('\n')))

  const statusAriaLabel = [actionLabel, displayTitle].filter(Boolean).join(' ')

  return (
    <div
      className="not-prose kv-timeline-notice"
      data-timeline-notice="schedule"
      data-schedule-action={receipt.action}
      data-schedule-phase={isRunning ? 'running' : effectivePhase}
      role={isRunning || isFailed ? 'status' : undefined}
      aria-label={isRunning || isFailed ? statusAriaLabel : undefined}
    >
      <div className="kv-timeline-notice-row">
        {canNavigate ? (
          <button
            type="button"
            className="kv-timeline-notice-pill"
            title={tooltip}
            onClick={() => setHash(receipt.taskId && effectivePhase === 'confirmed' ? scheduleHash(receipt.taskId) : '#chat/schedules')}
          >
            {content}
          </button>
        ) : isFailed && effectiveError ? (
          <button
            type="button"
            className="kv-timeline-notice-pill"
            data-tone="danger"
            aria-expanded={longError ? errorExpanded : undefined}
            title={tooltip}
            onClick={() => setErrorExpanded(v => !v)}
          >
            {content}
          </button>
        ) : (
          <span
            className="kv-timeline-notice-pill"
            data-tone={isFailed ? 'danger' : undefined}
            title={tooltip}
          >
            {content}
          </span>
        )}
      </div>
      {isFailed && effectiveError && (
        <div
          className={`kv-timeline-notice-detail${longError && !errorExpanded ? ' line-clamp-2' : ''}`}
          data-tone="danger"
        >
          {effectiveError}
        </div>
      )}
    </div>
  )
}

function BotCallNotice({ receipt }: { receipt: BotCallReceiptData }) {
  const zh = useLang() === 'zh'
  const { bots } = useBotsSnapshot()
  const replyTargets = useContext(BotDirectReplyTargets)
  const workRequestTargets = useContext(BotWorkRequestTargets)
  const [errorExpanded, setErrorExpanded] = useState(false)
  if (receipt.silent) return null

  const workTarget = receipt.requestId ? workRequestTargets.get(receipt.requestId) : undefined
  const isWorkReply = receipt.action === 'reply' && Boolean(receipt.requestId)
  const replyPeer = receipt.replyTo ? replyTargets.get(receipt.replyTo) : undefined
  const peer = !isWorkReply ? resolveBotByRef(bots, {
    id: receipt.peerRef ?? replyPeer?.peerBotId,
    name: receipt.peerName ?? receipt.peerRef ?? replyPeer?.peerName,
  }) : undefined
  const name = isWorkReply
    ? (workTarget?.senderName || '')
    : (peer?.name
      || receipt.peerName
      || replyPeer?.peerName
      || receipt.peerRef?.replace(/^@+/, '')
      || '')
  const avatar = peer?.avatar ?? receipt.embeddedAvatar
  const avatarColor = peer?.color ?? receipt.embeddedColor
  const isRunning = receipt.phase === 'running'
  const isFailed = receipt.phase === 'failed'

  const isCreate = receipt.action === 'create'
  const actionLabel = isRunning
    ? (isCreate
      ? (name ? (zh ? '正在创建数字员工' : 'Creating bot') : (zh ? '正在创建数字员工' : 'Creating bot'))
      : isWorkReply
        ? (name ? (zh ? '正在回复对话' : 'Replying to chat') : (zh ? '正在回复工作会话' : 'Replying to work chat'))
        : (name ? (zh ? '正在发消息给' : 'Sending message to') : (zh ? '正在发送私聊回复' : 'Sending private reply')))
    : (isCreate
      ? (zh ? '未能创建数字员工' : 'Failed to create bot')
      : isWorkReply
        ? (name ? (zh ? '未能回复对话' : 'Failed to reply to chat') : (zh ? '回复工作会话失败' : 'Failed to reply to work chat'))
        : (name ? (zh ? '未能发消息给' : 'Failed to send message to') : (zh ? '发送私聊消息失败' : 'Failed to send private message')))

  const tooltip = [actionLabel, name, receipt.subject ?? workTarget?.subject].filter(Boolean).join(' · ')
  const longError = Boolean(receipt.error && (receipt.error.length > 180 || receipt.error.includes('\n')))

  const content = name ? (
    <>
      <span className={`shrink-0${isRunning ? ' chat-motion-tool-shimmer' : ''}`}>{actionLabel}</span>
      <span className="kv-timeline-notice-entity">
        <span className="inline-flex shrink-0 items-center" aria-hidden="true">
          {isWorkReply
            ? <GitBranch size={14} />
            : avatar
              ? <BotAvatar avatar={avatar} color={avatarColor} size={16} roundedFull />
              : <Bot size={14} />}
        </span>
        <span className="kv-timeline-notice-name">{name}</span>
      </span>
    </>
  ) : (
    <>
      {isFailed
        ? <AlertCircle size={13} strokeWidth={1.85} className="shrink-0" aria-hidden="true" />
        : isWorkReply
          ? <GitBranch size={14} className="shrink-0" aria-hidden="true" />
          : <Bot size={14} className="shrink-0" aria-hidden="true" />}
      <span className={`min-w-0 truncate${isRunning ? ' chat-motion-tool-shimmer' : ''}`}>{actionLabel}</span>
    </>
  )

  const statusAriaLabel = [actionLabel, name].filter(Boolean).join(' ')

  return (
    <div
      className="not-prose kv-timeline-notice"
      data-timeline-notice="bot-call"
      data-bot-phase={receipt.phase}
      role="status"
      aria-label={statusAriaLabel}
    >
      <div className="kv-timeline-notice-row">
        {isFailed && receipt.error ? (
          <button
            type="button"
            className="kv-timeline-notice-pill"
            data-tone="danger"
            aria-expanded={longError ? errorExpanded : undefined}
            title={tooltip}
            onClick={() => setErrorExpanded(v => !v)}
          >
            {content}
          </button>
        ) : (
          <span
            className="kv-timeline-notice-pill"
            data-tone={isFailed ? 'danger' : undefined}
            title={tooltip}
          >
            {content}
          </span>
        )}
      </div>
      {isFailed && receipt.error && (
        <div
          className={`kv-timeline-notice-detail${longError && !errorExpanded ? ' line-clamp-2' : ''}`}
          data-tone="danger"
        >
          {receipt.error}
        </div>
      )}
    </div>
  )
}

export function McpActionReceipt({ receipt }: { receipt: McpActionReceiptData }) {
  const zh = useLang() === 'zh'
  const openConversation = useContext(OpenDelegatedConversation)
  if (receipt.resource === 'schedule') return <ScheduleTimelineNotice receipt={receipt} />
  if (receipt.resource === 'bot-call') return <BotCallNotice receipt={receipt} />
  if (receipt.resource === 'bot-send') return <BotSendReceipt receipt={receipt} />
  if (receipt.resource === 'bot-work-reply') return <BotWorkReplyReceipt receipt={receipt} />
  if (receipt.resource === 'bot-direct-message') {
    if (receipt.silent) return null
    return (
      <BotDirectReceipt
        reference={receipt.reference}
        peerName={receipt.peerName}
        subject={receipt.subject}
        targetConversationId={receipt.targetConversationId}
        embeddedAvatar={receipt.embeddedAvatar}
        embeddedColor={receipt.embeddedColor}
      />
    )
  }
  return <div className="not-prose kv-agent-events">
    {receipt.rows.map(row => {
      const Icon = row.kind === 'forked' ? GitFork : MessageSquarePlus
      const title = row.title || (row.kind === 'forked'
        ? (zh ? '分叉对话' : 'Forked conversation')
        : receipt.rows.length > 1 ? (zh ? `对话 ${row.index + 1}` : `Conversation ${row.index + 1}`)
          : (zh ? '新对话' : 'New conversation'))
      const action = row.kind === 'failed' ? (zh ? '创建失败' : 'Creation failed')
        : row.kind === 'forked' ? (zh ? '已分叉' : 'Forked') : (zh ? '已创建' : 'Created')
      const issue = row.kind === 'failed' ? row.error : row.warning
      return <div key={row.index} className="kv-agent-event flex-wrap">
        <Icon size={14} className="shrink-0" aria-hidden />
        <span className="min-w-0 truncate text-sm text-[var(--text)]" title={title}>{title}</span>
        <span className="text-xs text-[var(--text-muted)]">{action}</span>
        {row.kind !== 'failed' && openConversation && <Button size="sm" variant="ghost"
          aria-label={zh ? `打开 ${title}` : `Open ${title}`} onClick={() => openConversation(row.conversationId)}>
          <ArrowUpRight size={14} aria-hidden />{zh ? '打开对话' : 'Open conversation'}
        </Button>}
        {issue && <span className="basis-full break-words text-xs text-[var(--danger)]">{issue}</span>}
      </div>
    })}
  </div>
}

const peerPhaseLabels: Record<BotPeerRequestStatus['phase'], [string, string]> = {
  queued: ['等待投递', 'Queued'],
  working: ['处理中', 'In progress'],
  waiting: ['等待回复', 'Awaiting reply'],
  reply_pending: ['回复等待投递', 'Reply queued'],
  needs_input: ['需要补充', 'Needs input'],
  completed: ['已完成', 'Completed'],
  failed: ['协作失败', 'Request failed'],
  reply_failed: ['回复投递失败', 'Reply delivery failed'],
}

function usePeerRequestStatus(requestId?: string): BotPeerRequestStatus | null | undefined {
  const [snapshot, setSnapshot] = useState<{ requestId: string; status: BotPeerRequestStatus | null }>()
  useEffect(() => {
    if (!requestId) return
    let disposed = false
    let sequence = 0
    let unlisten: (() => void) | undefined
    const refresh = () => {
      const revision = ++sequence
      void api.botsGetPeerRequest(requestId).then(status => {
        if (!disposed && revision === sequence) setSnapshot({ requestId, status })
      }).catch(() => {})
    }
    void api.onBotPeerChanged(changedId => {
      if (changedId === requestId) refresh()
    }).then(cleanup => {
      if (disposed) cleanup()
      else {
        unlisten = cleanup
        refresh()
      }
    }).catch(() => { if (!disposed) refresh() })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [requestId])
  return requestId && snapshot?.requestId === requestId ? snapshot.status : undefined
}

export function BotWorkReplyReceipt({
  receipt,
  standalone = false,
}: {
  receipt: BotWorkReplyReceiptData
  standalone?: boolean
}) {
  const zh = useLang() === 'zh'
  const openConversation = useContext(OpenDelegatedConversation)
  const workTargets = useContext(BotWorkRequestTargets)
  const status = usePeerRequestStatus(receipt.requestId)
  const origin = workTargets.get(receipt.requestId)
  const targetConversationId = receipt.targetConversationId ?? origin?.sourceConversationId
  const displayName = receipt.targetConversationTitle
    || origin?.senderName
    || (zh ? '当前工作会话' : 'Work chat')
  const automation = status?.automation || targetConversationId?.startsWith('auto_')
  const deliveryFailed = status?.phase === 'reply_failed' || (!automation && status?.phase === 'failed')
  const reportedFailure = receipt.replyKind === 'failed'
  const needsInput = receipt.replyKind === 'needs_input'
  const actionText = automation
    ? (zh ? '已记录自动化回执' : 'Automation reply recorded')
    : deliveryFailed
      ? (zh ? '未能回复对话' : 'Failed to reply to chat')
      : (zh ? '已回复对话' : 'Replied to chat')
  const phaseSuffix = deliveryFailed && status
    ? peerPhaseLabels[status.phase][zh ? 0 : 1]
    : reportedFailure
      ? (zh ? '协作失败' : 'Failed')
      : needsInput
        ? (zh ? '等待补充' : 'Needs input')
        : null
  const isDanger = deliveryFailed || reportedFailure
  const tooltip = [actionText, displayName, origin?.subject].filter(Boolean).join(' · ')
  const focusId = receipt.messageId ?? receipt.requestId

  const content = (
    <>
      <span className="shrink-0">{actionText}</span>
      <span className="kv-timeline-notice-entity">
        <GitBranch size={14} className="shrink-0" aria-hidden="true" />
        <span className="kv-timeline-notice-name">{displayName}</span>
      </span>
    </>
  )

  return (
    <div
      className="not-prose kv-timeline-notice"
      data-standalone={standalone || undefined}
      data-timeline-notice="bot-work-reply"
    >
      <div className="kv-timeline-notice-row">
        {!automation && targetConversationId && openConversation ? (
          <button
            type="button"
            className="kv-timeline-notice-pill"
            data-tone={isDanger ? 'danger' : undefined}
            title={tooltip}
            onClick={() => openConversation(targetConversationId, focusId)}
          >
            {content}
          </button>
        ) : (
          <span
            className="kv-timeline-notice-pill"
            data-tone={isDanger ? 'danger' : undefined}
            title={tooltip}
          >
            {content}
          </span>
        )}
        {phaseSuffix && (
          <span className="kv-timeline-notice-status" data-tone={isDanger ? 'danger' : undefined}>
            · {phaseSuffix}
          </span>
        )}
      </div>
      {status?.detail && deliveryFailed && (
        <div className="kv-timeline-notice-detail" data-tone="danger">
          {status.detail}
        </div>
      )}
    </div>
  )
}

function BotSendReceipt({ receipt }: { receipt: Extract<McpActionReceiptData, { resource: 'bot-send' }> }) {
  const zh = useLang() === 'zh'
  const openConversation = useContext(OpenDelegatedConversation)
  const { bots } = useBotsSnapshot()
  const requestId = receipt.requestId
  const status = usePeerRequestStatus(requestId)
  const targetBot = resolveBotByRef(bots, {
    id: receipt.toBotId,
    name: receipt.toBotName,
    homeConversationId: receipt.targetConversationId,
  })
  const displayName = targetBot?.name || receipt.toBotName
  const avatar = targetBot?.avatar ?? receipt.embeddedAvatar
  const avatarColor = targetBot?.color ?? receipt.embeddedColor
  const targetConversationId = receipt.targetConversationId
  const detailIsError = status?.phase === 'failed' || status?.phase === 'reply_failed'
  const isQuietNote = receipt.delivery === 'recorded_quietly' || receipt.purpose === 'status'
  const actionText = detailIsError
    ? (zh ? '未能发消息给' : 'Failed to send message to')
    : receipt.delivery === 'created_and_dispatched'
      ? (zh ? '已创建并派发任务给' : 'Created and assigned to')
      : receipt.delivery === 'created'
        ? (zh ? '已创建数字员工' : 'Created bot')
        : isQuietNote
          ? (zh ? '已同步事项备注给' : 'Status note sent to')
          : (zh ? '已发消息给' : 'Message sent to')
  const phaseSuffix = status && (detailIsError || status.phase === 'needs_input')
    ? peerPhaseLabels[status.phase][zh ? 0 : 1]
    : null
  const tooltip = [actionText, displayName, receipt.subject].filter(Boolean).join(' · ')

  const content = (
    <>
      <span className="shrink-0">{actionText}</span>
      <span className="kv-timeline-notice-entity">
        <span className="inline-flex shrink-0 items-center" aria-hidden="true">
          {avatar
            ? <BotAvatar avatar={avatar} color={avatarColor} size={16} roundedFull />
            : <Bot size={14} />}
        </span>
        <span className="kv-timeline-notice-name">{displayName}</span>
      </span>
    </>
  )

  return (
    <div
      className="not-prose kv-timeline-notice"
      data-timeline-notice="bot-send"
    >
      <div className="kv-timeline-notice-row">
        {targetConversationId && openConversation ? (
          <button
            type="button"
            className="kv-timeline-notice-pill"
            data-tone={detailIsError ? 'danger' : undefined}
            title={tooltip}
            onClick={() => openConversation(targetConversationId, requestId)}
          >
            {content}
          </button>
        ) : (
          <span
            className="kv-timeline-notice-pill"
            data-tone={detailIsError ? 'danger' : undefined}
            title={tooltip}
          >
            {content}
          </span>
        )}
        {phaseSuffix && (
          <span className="kv-timeline-notice-status" data-tone={detailIsError ? 'danger' : undefined}>
            · {phaseSuffix}
          </span>
        )}
      </div>
      {status?.detail && (
        <div className="kv-timeline-notice-detail" data-tone={detailIsError ? 'danger' : undefined}>
          {status.detail}
        </div>
      )}
    </div>
  )
}
