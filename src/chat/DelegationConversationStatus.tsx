import { Users } from 'lucide-react'
import { AgentIcon } from '../components/AgentIcon'
import type { Lang } from '../components/i18n'
import { isDelegationPending, useDelegationProjection } from './delegation'
import { TimelineDivider } from './TimelineDivider'

type DelegationStatusProps = {
  conversationId: string | null
  lang: Lang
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

export function DelegationComposerStatus({ conversationId, lang }: DelegationStatusProps) {
  const { children } = useDelegationProjection(conversationId)
  const active = children.filter(child => isDelegationPending(child.status))
  if (!active.length) return null
  const awaitingInput = active.filter(child => child.waitingForInput).length
  const zh = lang === 'zh'
  const label = zh ? `${active.length} 个委派任务进行中`
    : `${active.length} delegated ${active.length === 1 ? 'task' : 'tasks'} in progress`
  const waiting = awaitingInput ? zh ? `${awaitingInput} 个等待确认` : `${awaitingInput} awaiting input` : ''
  return <span className="chat-composer-status-item" role="status">
    <Users size={14} aria-hidden="true" />
    <span>{label}{waiting && ` · ${waiting}`}</span>
  </span>
}
