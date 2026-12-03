import { useContext } from 'react'
import { Users } from 'lucide-react'
import { AgentIcon } from '../components/AgentIcon'
import { useLang, type Lang } from '../components/i18n'
import { asSubagentMember, delegationStatusLabel, DelegationProjectionContext, isDelegationPending, OpenDelegatedConversation, useDelegationProjection } from './delegation'
import { SharedSubagentGroup } from './SharedSubagentGroup'
import { TimelineDivider } from './TimelineDivider'

type DelegationStatusProps = {
  conversationId: string | null
  lang: Lang
}

export function DelegationCompletion({ taskId, timestamp }: { taskId: string; timestamp: number }) {
  const zh = useLang() === 'zh'
  const child = useContext(DelegationProjectionContext).children.find(child => child.taskId === taskId)
  const open = useContext(OpenDelegatedConversation)
  const fallback = zh ? '委派任务已结束' : 'Delegated task ended'
  if (!child) return <div className="kv-subagent-line text-[var(--text-muted)]">
    <Users size={14} aria-hidden="true" />{fallback}
  </div>
  const original = child.originalTurn
    ? { ...child, ...child.originalTurn, activity: null, waitingForInput: false }
    : child
  const member = asSubagentMember(original, open, zh)
  const pending = isDelegationPending(original.status)
  const label = pending ? fallback : delegationStatusLabel(original.status, zh, false, false)
  const summary = `${child.title} · ${label}`
  return <SharedSubagentGroup members={[{
    ...member,
    state: pending ? 'unknown' : member.state,
    statusLabel: label,
    reportedAt: timestamp * 1000,
    openLabel: zh ? `打开子对话 · ${summary}` : `Open child conversation · ${summary}`,
  }]} />
}

export function DelegationOrigin({ conversationId, lang, onOpenConversation }: DelegationStatusProps & {
  onOpenConversation?: (id: string) => void
}) {
  const { parent } = useDelegationProjection(conversationId)
  if (!parent) return null
  const zh = lang === 'zh'
  const name = parent.agentName
  const label = name ? (zh ? `由 ${name} 委派` : `Delegated by ${name}`) : (zh ? '委派自对话' : 'Delegated from')
  const title = parent.title || (zh ? '父对话' : 'Parent conversation')
  const openLabel = zh ? `打开父对话 ${title}` : `Open parent conversation ${title}`
  return <div className="chat-content-inset shrink-0 px-6 pt-2 [container-type:inline-size]">
    <TimelineDivider label={label} title={title}
      action={onOpenConversation && { label: openLabel, open: () => onOpenConversation(parent.threadId) }}>
      <span className="inline-flex min-w-0 max-w-[min(85cqi,32rem)] items-center gap-1.5">
        {parent.agentId && <AgentIcon id={parent.agentId} size={14} className="shrink-0" />}
        <span className="truncate">{label} · {title}</span>
      </span>
    </TimelineDivider>
  </div>
}
