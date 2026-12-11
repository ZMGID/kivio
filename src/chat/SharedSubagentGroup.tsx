import { useEffect, useId, useState } from 'react'
import { ChevronDown, ChevronRight, List, Radio } from 'lucide-react'
import { subagentProgress } from '../api/subagents'
import { AgentIcon } from '../components/AgentIcon'
import { Button, IconButton } from '../components/Button'
import { useLang } from '../components/i18n'
import { SubagentDialog } from './AgentHub'
import { AgentOutput, AgentProgress, AgentStatus } from './AgentProgress'
import { openPeerThreadViewer, parsePeerDelegatedThreadId } from './peerThreadViewerStore'
import { formatWorkDuration } from './segments'
import { timeLabel } from './mediaFormat'
import { useWorkDisclosure } from './workDisclosure'
import './AgentHub.css'

type MemberState = 'queued' | 'running' | 'completed' | 'failed' | 'cancelled' | 'unknown'

export type SharedSubagentMember = {
  id: string
  name: string
  provider?: string
  state: MemberState
  statusLabel?: string
  activity?: string
  startedAt?: number
  completedAt?: number
  /** Time the parent received this task's completion notice, in milliseconds. */
  reportedAt?: number
  durationMs?: number
  task?: string
  result?: string
  error?: string
  model?: string
  progress?: unknown
  usage?: string
  note?: string
  onOpen?: () => void
  openLabel?: string
  peerThreadId?: string
}

const statusCounts: Record<MemberState, string> = {
  running: 'running',
  queued: 'queued',
  completed: 'completed',
  failed: 'failed',
  cancelled: 'cancelled',
  unknown: 'unknown',
}

function SubagentProvider({ provider, state }: { provider?: string; state?: MemberState }) {
  if (!provider) return null
  return <span className="kv-subagent-provider" title={provider} aria-hidden="true">
    <AgentIcon id={provider} size={18} />
    {state && <span className="kv-subagent-dot" data-state={state} />}
  </span>
}

function GroupStatus({ members }: { members: readonly SharedSubagentMember[] }) {
  return Object.entries(statusCounts).flatMap(([state, defaultLabel]) => {
    const counts = new Map<string, number>()
    for (const member of members) {
      if (member.state !== state) continue
      const label = member.statusLabel || defaultLabel
      counts.set(label, (counts.get(label) ?? 0) + 1)
    }
    return [...counts].map(([label, count]) => <AgentStatus key={`${state}:${label}`} state={state} label={`${count} ${label}`} />)
  })
}

function elapsedMs(member: SharedSubagentMember, now: number): number | undefined {
  const { state, startedAt, completedAt, durationMs } = member
  if (state === 'running' && startedAt != null) return Math.max(0, now - startedAt)
  if (durationMs != null) return durationMs
  if (startedAt != null && completedAt != null) return Math.max(0, completedAt - startedAt)
  return undefined
}

function groupElapsed(members: readonly SharedSubagentMember[], elapsed: readonly (number | undefined)[]) {
  const spans = members.flatMap((member, index) => {
    const duration = elapsed[index]
    return duration == null ? [] : [{ start: member.startedAt, duration }]
  })
  if (!spans.length) return undefined
  const ranges = spans.flatMap(({ start, duration }) => start == null ? [] : [{ start, end: start + duration }])
  if (ranges.length === spans.length) {
    return Math.max(...ranges.map(range => range.end)) - Math.min(...ranges.map(range => range.start))
  }
  return Math.max(...spans.map(span => span.duration))
}

function Elapsed({ duration, decorative }: { duration?: number; decorative?: boolean }) {
  if (duration == null || !Number.isFinite(duration)) return null
  return <span className="kv-subagent-elapsed" aria-hidden={decorative}>{duration < 1000 ? '<1s' : formatWorkDuration(duration)}</span>
}

export function SharedSubagentGroup({ members, live = false, disclosureId, flat = false }: {
  members: readonly SharedSubagentMember[]; live?: boolean; disclosureId?: string; flat?: boolean
}) {
  const lang = useLang()
  const zh = lang === 'zh'
  const [expanded, setExpanded] = useWorkDisclosure('subagent-group', disclosureId)
  const [openId, setOpenId] = useState<string | null>(null)
  const [hoverId, setHoverId] = useState<string | null>(null)
  const [now, setNow] = useState(Date.now)
  const bodyId = useId()
  const summaryId = useId()
  const ticking = members.some(member => member.state === 'running' && member.startedAt != null)
  useEffect(() => {
    if (!ticking) return
    setNow(Date.now())
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [ticking])
  useEffect(() => {
    if (!hoverId) return
    const dismissOnEscape = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setHoverId(null)
    }
    window.addEventListener('keydown', dismissOnEscape)
    return () => window.removeEventListener('keydown', dismissOnEscape)
  }, [hoverId])
  if (!members.length) return null

  const elapsed = members.map(member => elapsedMs(member, now))
  const opened = members.find(member => member.id === openId)
  const count = members.length
  const grouped = !flat && count > 1
  const title = zh ? `${count} 个子代理` : `${count} subagents`
  const showMembers = !grouped || expanded
  return <section data-subagent-group="" data-has-details={members.some(member => member.onOpen && member.reportedAt == null)}
    className={`not-prose min-w-0${live ? ' chat-motion-bubble-in' : ''}`}>
    {grouped && <button type="button" className="kv-subagent-line kv-subagent-heading" aria-label={title} aria-describedby={summaryId}
      aria-controls={bodyId} aria-expanded={expanded} data-chat-disclosure
      data-active={members.some(member => member.state === 'running' || member.state === 'queued')}
      onClick={() => {
        setExpanded(!expanded)
        setHoverId(null)
      }}>
      <span className="kv-subagent-providers" aria-hidden="true">
        {members.slice(0, 3).map(member => <SubagentProvider key={member.id} provider={member.provider} />)}
        {count > 3 && <span className="kv-subagent-provider">+{count - 3}</span>}
      </span>
      <span className="kv-subagent-row-text">
        <span className="truncate font-medium">{title}</span>
        <span id={summaryId} className="kv-subagent-counts" aria-live="polite">
          <GroupStatus members={members} />
        </span>
      </span>
      <Elapsed duration={groupElapsed(members, elapsed)} />
      <ChevronDown size={16} aria-hidden="true" className="kv-subagent-chevron" />
    </button>}
    <ul id={bodyId} hidden={!showMembers} className="kv-subagent-rows">
      {showMembers && members.map((member, index) => {
        const progress = subagentProgress(member.progress)
        const currentActivity = member.activity || progress?.currentToolIntent || progress?.currentTool || progress?.stage
        const hint = member.error || (member.state === 'running' ? currentActivity : member.result)
          || progress?.preview || progress?.recentOutput?.at(-1) || member.activity || member.task
        const summary = hint?.trim().replace(/\s+/g, ' ')
        const preview = summary && summary.length > 160 ? `${summary.slice(0, 160).trimEnd()}…` : summary
        const detailsLabel = zh ? `查看详情 ${member.name}` : `View details for ${member.name}`
        const previewId = `${bodyId}-preview-${index}`
        const statusId = `${bodyId}-status-${index}`
        const isCompletionNotice = member.reportedAt != null
        const describedBy = [member.onOpen && statusId, preview && previewId].filter(Boolean).join(' ')
        const status = <span id={statusId} className="shrink-0">
          <AgentStatus state={member.state} label={member.statusLabel} />
        </span>
        const name = <span className="truncate font-medium">{member.name}</span>
        const showDetails = () => {
          setExpanded(true)
          setHoverId(null)
          setOpenId(member.id)
        }
        return <li key={member.id} className="kv-subagent-row"
          onPointerEnter={event => { if (event.pointerType === 'mouse') setHoverId(member.id) }}
          onPointerLeave={() => setHoverId(null)}>
          <button type="button" className="kv-subagent-line kv-subagent-member"
            aria-label={member.onOpen ? member.openLabel || member.name : undefined}
            aria-describedby={describedBy || undefined}
            aria-haspopup={member.onOpen ? undefined : 'dialog'} onClick={member.onOpen ?? showDetails}>
            <SubagentProvider provider={member.provider} state={member.state} />
            <span className="kv-subagent-row-text">
              {isCompletionNotice ? <span className="flex min-w-0 items-baseline gap-2">{name}{status}</span> : name}
              {preview && <span id={previewId} aria-hidden="true" className="truncate kv-subagent-preview" data-error={Boolean(member.error)}>{preview}</span>}
              {!isCompletionNotice && !preview && status}
            </span>
            {!isCompletionNotice && preview && <span className={member.state === 'completed' && member.provider ? 'sr-only' : 'shrink-0'}>{status}</span>}
            {member.reportedAt != null
              ? <time className="kv-subagent-elapsed" dateTime={new Date(member.reportedAt).toISOString()}>{timeLabel(member.reportedAt, zh)}</time>
              : <Elapsed duration={elapsed[index]} decorative />}
            <ChevronRight size={14} className="kv-subagent-chevron" aria-hidden="true" />
          </button>
          {member.onOpen && member.reportedAt == null && <IconButton label={detailsLabel} variant="ghost" size="xs" className="kv-subagent-details" aria-haspopup="dialog" onClick={showDetails}>
            <List size={14} aria-hidden="true" />
          </IconButton>}
          {hoverId === member.id && <div className="kv-subagent-hover" aria-hidden="true">
            <strong>{member.name}</strong>
            {member.model && <span>{member.model}</span>}
            <AgentStatus state={member.state} label={member.statusLabel} />
            {preview && <span>{preview}</span>}
          </div>}
        </li>
      })}
    </ul>
    {opened && <SubagentDialog title={opened.name} onClose={() => setOpenId(null)}>
      <div className="kv-agent-panel-scroll space-y-4 text-[13px] leading-6 custom-scrollbar">
        <article className="kv-agent-answer space-y-2">
          <div className="flex flex-wrap items-center gap-2">
            <SubagentProvider provider={opened.provider} />
            <AgentStatus state={opened.state} label={opened.statusLabel} />
            {subagentProgress(opened.progress)?.durationMs == null && <Elapsed duration={elapsed[members.indexOf(opened)]} />}
            {(() => {
              const peerTarget = parsePeerDelegatedThreadId(opened.peerThreadId ?? opened.id)
              if (!peerTarget) return null
              return (
                <Button
                  size="sm"
                  variant="primary"
                  onClick={() => {
                    setOpenId(null)
                    openPeerThreadViewer({ ...peerTarget, title: opened.name })
                  }}
                >
                  <Radio size={13} aria-hidden="true" />
                  <span>{zh ? '查看远端实时流' : 'Watch live stream'}</span>
                </Button>
              )
            })()}
          </div>
          {opened.model && <p className="break-words text-xs text-[var(--text-muted)]">{opened.model}</p>}
          {opened.task && <div><span className="text-xs text-[var(--text-muted)]">{zh ? '任务' : 'Task'}</span><AgentOutput content={opened.task} /></div>}
          <AgentProgress value={opened.progress} zh={zh} />
          {opened.activity && <p className="break-words">{opened.activity}</p>}
          {opened.usage && <p className="text-xs text-[var(--text-muted)]">{opened.usage} tokens</p>}
          {opened.result && <div><span className="text-xs text-[var(--text-muted)]">{zh ? '回答' : 'Reply'}</span><AgentOutput content={opened.result} /></div>}
          {opened.note && <p className="text-xs text-[var(--text-muted)]">{opened.note}</p>}
          {opened.error && <p role="alert" className="whitespace-pre-wrap break-words text-[var(--danger)]">{opened.error}</p>}
        </article>
      </div>
    </SubagentDialog>}
  </section>
}
