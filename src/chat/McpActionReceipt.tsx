import { useContext } from 'react'
import { ArrowUpRight, Clock, GitFork, MessageSquarePlus } from 'lucide-react'
import { Button } from '../components/Button'
import { useLang, useT } from '../components/i18n'
import { hashPath, isChatPopoutRoute, setHash } from './chatRoutes'
import { OpenDelegatedConversation } from './delegation'
import type { McpActionReceiptData } from './mcpActionReceipts'
import './AgentHub.css'

export function ScheduledTasksLink() {
  const zh = useLang() === 'zh'
  if (isChatPopoutRoute(hashPath())) return null
  return <Button size="sm" variant="ghost" onClick={() => setHash('#chat/schedules')}>
    <ArrowUpRight size={14} aria-hidden />{zh ? '查看定时任务' : 'View scheduled tasks'}
  </Button>
}

export function McpActionReceipt({ receipt }: { receipt: Exclude<McpActionReceiptData, { resource: 'schedule-call' }> }) {
  const zh = useLang() === 'zh'
  const t = useT()
  const openConversation = useContext(OpenDelegatedConversation)
  if (receipt.resource === 'schedule') {
    const action = receipt.action === 'create' ? (zh ? '已创建定时任务' : 'Scheduled task created')
      : receipt.action === 'update' ? (zh ? '已更新定时任务' : 'Scheduled task updated')
        : (zh ? '已请求运行定时任务' : 'Scheduled task run requested')
    return <div className="not-prose kv-agent-event flex-wrap">
      <Clock size={14} className="shrink-0" aria-hidden />
      {receipt.title && <span className="min-w-0 truncate text-sm text-[var(--text)]" title={receipt.title}>{receipt.title}</span>}
      <span className="text-xs text-[var(--text-muted)]">{action}</span>
      {receipt.nextRunAt && <span className="text-xs text-[var(--text-muted)]">{t.chatSchedulesNextRun} {receipt.nextRunAt}</span>}
      <ScheduledTasksLink />
    </div>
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
