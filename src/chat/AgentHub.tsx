import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { Activity, ArrowLeft, ChevronRight, Square, Users, Wrench, X } from 'lucide-react'
import { AgentIcon } from '../components/AgentIcon'
import { Button, IconButton } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import { useLang } from '../components/i18n'
import { Input } from '../settings/public/controls'
import { parsedRecord, record, subagentProgress, subagentsApi, text, type SubagentActivity, type SubagentRoster, type SubagentTranscriptEntry, type SubagentView } from '../api/subagents'
import { AgentAvatar } from './AgentAvatar'
import { AgentStatus } from './AgentProgress'
import { useSubagentRoster } from './useSubagentRoster'
import { ChatMarkdown } from './ChatMarkdown'
import { requestDockSubagent, type DockSubagent } from './dock/dockPreview'
import { TimelineDivider } from './TimelineDivider'
import { cancelDelegatedTask, delegationStatusLabel, isDelegationPending, type DelegationChild } from './delegation'
import './AgentHub.css'

const errorText = (error: unknown) => error instanceof Error ? error.message : String(error)

const lifecycleLabels = new Map<string, [string, string]>([
  ['turn_start', ['开始执行', 'Run started']],
  ['turn_end', ['运行结束', 'Run ended']],
  ['completed', ['已完成', 'Completed']],
  ['failed', ['失败', 'Failed']],
  ['aborted', ['已停止', 'Stopped']],
  ['compaction', ['压缩上下文', 'Context compacted']],
])

function lifecycleLabel(status: string, zh: boolean) {
  return lifecycleLabels.get(status)?.[zh ? 0 : 1]
}

export function DelegationTaskListRow({ child, conversationId, onOpenConversation }: {
  child: DelegationChild
  conversationId: string
  onOpenConversation?: (id: string) => void
}) {
  const zh = useLang() === 'zh'
  const [stopping, setStopping] = useState(false)
  const remote = child.threadId.startsWith('peer:')
  const openConversation = remote ? undefined : onOpenConversation
  const title = child.title || (zh ? '委派任务' : 'Delegated task')
  const detail = child.error || child.activity
  const label = delegationStatusLabel(child.status, zh, child.waitingForInput, remote)
  const status = child.waitingForInput ? 'waiting_for_input' : child.status
  const stop = async () => {
    setStopping(true)
    try { await cancelDelegatedTask(conversationId, child.currentTaskId ?? child.taskId) }
    catch (error) { notifyError(errorText(error)) }
    finally { setStopping(false) }
  }
  const content = <>
    {child.runtime && <AgentIcon id={child.runtime} size={16} className="shrink-0" />}
    <span className="flex min-w-0 flex-1 flex-col">
      <span className="truncate font-medium">{title}</span>
      {detail && <span className="truncate text-[11px] text-[var(--text-muted)]">{detail}</span>}
    </span>
    <AgentStatus state={status} label={label} zh={zh} />
    {openConversation && <ChevronRight size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />}
  </>
  return <div className="group/agent flex items-center">
    {openConversation ? <button type="button" className="kv-agent-list-row" title={detail ?? title}
      onClick={() => openConversation(child.threadId)}>{content}</button>
      : <div className="kv-agent-list-row" title={detail ?? title}>{content}</div>}
    {!remote && isDelegationPending(child.status) && <IconButton variant="ghost" size="sm" disabled={stopping}
      label={zh ? `停止 ${title}` : `Stop ${title}`}
      className="shrink-0 opacity-0 transition-opacity focus-visible:opacity-100 group-hover/agent:opacity-100"
      onClick={() => void stop()}>
      <Square size={12} strokeWidth={2} aria-hidden="true" />
    </IconButton>}
  </div>
}

export function SubagentTaskList({ conversationId, roster, delegated = [], onOpenConversation }: {
  conversationId: string
  roster: SubagentRoster | null
  delegated?: readonly DelegationChild[]
  onOpenConversation?: (id: string) => void
}) {
  const zh = useLang() === 'zh'
  const [showActivity, setShowActivity] = useState(false)
  const agents = roster?.agents ?? []
  if (!agents.length && !delegated.length) return null
  const active = agents.filter(agent => agent.status === 'running')
  const finished = agents.filter(agent => agent.status !== 'running')
  const activeDelegations = delegated.filter(child => isDelegationPending(child.status))
  const finishedDelegations = delegated.filter(child => !isDelegationPending(child.status))
  const finishedCount = finished.length + finishedDelegations.length
  const delegatedRow = (child: DelegationChild) => <DelegationTaskListRow key={child.taskId} child={child}
    conversationId={conversationId} onOpenConversation={onOpenConversation} />
  const agentRow = (agent: SubagentView) => <button key={agent.id} type="button" className="kv-agent-list-row" onClick={() => requestDockSubagent({ conversationId, agentId: agent.id })}>
    <AgentAvatar agentId={agent.id} />
    <span className="min-w-0 flex-1 truncate font-medium">{agent.displayName || agent.id}</span>
    <AgentStatus state={displayStatus(agent)} zh={zh} />
    <ChevronRight size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
  </button>
  return <section className="kv-agent-task-list" aria-label={zh ? '子代理任务' : 'Subagent tasks'}>
    <header className="flex items-center gap-2 px-2 py-1.5">
      <Users size={15} aria-hidden="true" />
      <h3 className="min-w-0 flex-1 text-xs font-semibold">{zh ? '子代理' : 'Subagents'}</h3>
      {agents.length > 0 && <IconButton variant="ghost" aria-haspopup="dialog" label={zh ? '查看子代理活动' : 'View subagent activity'} onClick={() => setShowActivity(true)}><Activity size={15} /></IconButton>}
    </header>
    {active.length + activeDelegations.length > 0 && <section className="kv-agent-group">
      <h4>{zh ? '进行中' : 'Active'}</h4>
      {active.map(agentRow)}
      {activeDelegations.map(delegatedRow)}
    </section>}
    {finishedCount > 0 && <details className="kv-agent-group group/finished">
      <summary className="kv-agent-list-row list-none">
        <ChevronRight size={14} className="shrink-0 transition-transform group-open/finished:rotate-90" aria-hidden="true" />
        {zh ? '已结束' : 'Finished'} · {finishedCount}
      </summary>
      {finished.map(agentRow)}
      {finishedDelegations.map(delegatedRow)}
    </details>}
    {showActivity && <SubagentDialog title={zh ? '子代理活动' : 'Subagent activity'} onClose={() => setShowActivity(false)}>
      <SubagentActivityList conversationId={conversationId} roster={roster} onSelect={entry => {
        setShowActivity(false)
        requestDockSubagent({ conversationId, agentId: entry.agentId, entryId: entry.entryId })
      }} />
    </SubagentDialog>}
  </section>
}

export function SubagentDialog({ title, onClose, children }: {
  title: string; onClose: () => void; children: ReactNode
}) {
  const zh = useLang() === 'zh'
  const dialog = useRef<HTMLDialogElement>(null)
  const titleId = useId()
  const heading = useRef<HTMLHeadingElement>(null)
  useEffect(() => {
    const node = dialog.current
    if (!node) return
    const trigger = document.activeElement
    node.showModal()
    heading.current?.focus()
    return () => {
      node.close()
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus()
    }
  }, [])
  return createPortal(<dialog ref={dialog} className="kv-modal kv-subagent-dialog" aria-labelledby={titleId}
    onKeyDown={event => event.stopPropagation()}
    onCancel={event => { event.preventDefault(); onClose() }}>
    <div className="kv-agent-panel">
      <header className="kv-agent-panel-bar">
        <h2 id={titleId} tabIndex={-1} ref={heading} className="min-w-0 flex-1 truncate text-sm font-semibold">{title}</h2>
        <IconButton variant="ghost" label={zh ? '关闭' : 'Close'} onClick={onClose}><X size={17} /></IconButton>
      </header>
      {children}
    </div>
  </dialog>, document.body)
}

export function SubagentSidebar({ target, onBack, conversationTitle }: { target: DockSubagent; onBack?: () => void; conversationTitle?: string }) {
  const zh = useLang() === 'zh'
  const { conversationId, agentId, entryId } = target
  const { roster, error, refresh } = useSubagentRoster(conversationId)
  const selected = roster?.agents.find(agent => agent.id === agentId)
  const parent = roster?.agents.find(agent => agent.id === selected?.parentId)
  const mainParent = selected?.parentId.toLowerCase() === 'main'
  const parentTitle = mainParent ? conversationTitle || (zh ? '主对话' : 'Main conversation')
    : parent?.displayName || selected?.parentId
  const titleId = useId()
  const title = useRef<HTMLHeadingElement>(null)
  useLayoutEffect(() => {
    const trigger = document.activeElement
    title.current?.focus({ preventScroll: true })
    return () => {
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true })
    }
  }, [])
  return <section className="kv-agent-panel" aria-labelledby={titleId}>
    <header className="kv-agent-panel-bar">
      {onBack && <IconButton variant="ghost" label={zh ? '返回' : 'Back'} onClick={onBack}><ArrowLeft size={16} /></IconButton>}
      <h2 id={titleId} ref={title} tabIndex={-1} className="min-w-0 flex-1 truncate text-sm font-semibold">{selected?.displayName || agentId}</h2>
      {selected?.model && <span className="max-w-[45%] truncate text-xs text-[var(--text-muted)]" title={selected.model}>{selected.model}</span>}
      {selected && <AgentStatus state={displayStatus(selected)} zh={zh} />}
    </header>
    {selected
      ? <AgentTranscript key={selected.generation} conversationId={conversationId} agent={selected} entryId={entryId}
        origin={parentTitle && <TimelineDivider label={zh ? '子代理来源' : 'Subagent origin'} action={parent ? {
          label: parentTitle, open: () => requestDockSubagent({ conversationId, agentId: parent.id }),
        } : mainParent && onBack ? { label: parentTitle, open: onBack } : undefined}>
          <span className="inline-flex min-w-0 items-center gap-1.5">
            {parent ? <AgentAvatar agentId={parent.id} /> : mainParent && <AgentIcon id="kivio" size={14} />}
            <span className="truncate">{zh ? '父对话' : 'Subagent of'} · {parentTitle}</span>
          </span>
        </TimelineDivider>} />
      : <div className="kv-agent-panel-scroll custom-scrollbar text-sm">
        {error ? <div role="alert"><p className="mb-2 break-words">{error}</p><Button size="sm" onClick={refresh}>{zh ? '重试' : 'Retry'}</Button></div>
          : <p role="status" className="text-[var(--text-muted)]">{roster
            ? zh ? '没有可查看的对话' : 'No conversation available'
            : zh ? '正在加载…' : 'Loading…'}</p>}
      </div>}
  </section>
}

function SubagentActivityList({ conversationId, roster, onSelect }: {
  conversationId: string
  roster: SubagentRoster | null
  onSelect: (entry: SubagentActivity) => void
}) {
  const zh = useLang() === 'zh'
  const [rows, setRows] = useState<SubagentActivity[] | null>(null)
  const [error, setError] = useState('')
  const [revision, setRevision] = useState(0)
  const [query, setQuery] = useState('')
  const [kind, setKind] = useState<SubagentActivity['kind'] | 'all'>('all')
  const labels = {
    response: zh ? '回复' : 'Responses', tool: zh ? '工具' : 'Tools',
    message: zh ? '通信' : 'Messages', lifecycle: zh ? '运行' : 'Runs',
  } satisfies Record<SubagentActivity['kind'], string>
  const kinds = ['all', 'response', 'tool', 'message', 'lifecycle'] as const
  useEffect(() => {
    let active = true
    subagentsApi.activity(conversationId).then(entries => {
      if (active) { setRows(entries); setError('') }
    }).catch(error => { if (active) setError(errorText(error)) })
    return () => { active = false }
  }, [conversationId, revision])
  const names = new Map(roster?.agents.map(agent => [agent.id, agent.displayName || agent.id]))
  const term = query.trim().toLowerCase()
  const visible = rows?.filter(row => (kind === 'all' || row.kind === kind)
    && `${names.get(row.agentId) || row.agentId} ${row.summary}`.toLowerCase().includes(term))
  return <>
    <div className="kv-agent-activity-controls">
      <Input value={query} onChange={setQuery} placeholder={zh ? '搜索代理或内容' : 'Search agents or activity'} aria-label={zh ? '搜索活动' : 'Search activity'} />
      <Button size="sm" variant="ghost" onClick={() => setRevision(value => value + 1)}>{zh ? '刷新' : 'Refresh'}</Button>
    </div>
    <nav className="kv-agent-views" aria-label={zh ? '活动类型' : 'Activity type'}>
      {kinds.map(value => <button key={value} type="button" aria-pressed={kind === value} onClick={() => setKind(value)}>
        {value === 'all' ? zh ? '全部' : 'All' : labels[value]}
      </button>)}
    </nav>
    <div className="kv-agent-panel-scroll custom-scrollbar">
      <p className="mb-2 text-xs text-[var(--text-muted)]">{zh ? '最近记录，最多 200 条。点击可定位到原记录。' : 'Up to 200 recent events. Select an event to jump to its transcript.'}</p>
      {error && <p role="alert" className="my-2 break-words text-sm text-[var(--danger)]">{error}</p>}
      {!rows && !error && <p role="status">{zh ? '正在加载活动…' : 'Loading activity…'}</p>}
      {visible?.length === 0 && <p className="py-4 text-sm text-[var(--text-muted)]">{zh ? '没有匹配的活动' : 'No matching activity'}</p>}
      {visible?.map(row => <button type="button" key={`${row.agentId}:${row.entryId}`} className="kv-agent-list-row" onClick={() => onSelect(row)}>
        <span className="min-w-0 flex-1">
          <span className="block truncate font-medium">{names.get(row.agentId) || row.agentId} · {labels[row.kind]}</span>
          <span className="block truncate text-xs text-[var(--text-muted)]">{row.kind === 'lifecycle' ? lifecycleLabel(row.summary, zh) || row.summary : row.summary}</span>
        </span>
        {row.timestamp != null && <time className="shrink-0 text-xs text-[var(--text-muted)]">{new Date(row.timestamp).toLocaleTimeString()}</time>}
        <ChevronRight size={14} aria-hidden="true" />
      </button>)}
    </div>
  </>
}

function displayStatus(agent: SubagentView) {
  if (agent.status === 'running' || agent.status === 'aborted') return agent.status
  return subagentProgress(agent.progress)?.status || agent.status
}

function isConversationMessage(entry: SubagentTranscriptEntry) {
  if (entry.kind !== 'message' || !['user', 'assistant'].includes(entry.role)) return false
  const content = entry.content.trim()
  return Boolean(content) && (entry.role !== 'user' || !/^(<kivio_runtime_context>|<system-reminder>)/.test(content))
}

function AgentTranscript({ conversationId, agent, entryId, origin }: {
  origin: ReactNode
  conversationId: string; agent: SubagentView; entryId?: string
}) {
  const zh = useLang() === 'zh'
  const [entries, setEntries] = useState<SubagentTranscriptEntry[]>([])
  const [loaded, setLoaded] = useState(false)
  const [error, setError] = useState('')
  const [retry, setRetry] = useState(0)
  const scroll = useRef<HTMLDivElement>(null)
  const follow = useRef(true)
  const anchor = useRef<HTMLElement>(null)
  const selected = entries.find(entry => entry.id === entryId)
  const selectedLabel = selected && transcriptLifecycleLabel(selected, zh)
  const conversation = entries.filter(entry => isConversationMessage(entry) || transcriptTool(entry)
    || (entry === selected && (entry.role === 'irc' || selectedLabel)))
  const groups: [SubagentTranscriptEntry, ...SubagentTranscriptEntry[]][] = []
  for (const entry of conversation) {
    const previous = groups.at(-1)
    if (transcriptTool(entry) && previous && transcriptTool(previous[0])) previous.push(entry)
    else groups.push([entry])
  }
  const anchorAvailable = selected !== undefined && conversation.includes(selected)
  const { id, generation } = agent
  useEffect(() => {
    let cancelled = false
    let timer: ReturnType<typeof setTimeout> | undefined
    let cursor: Parameters<typeof subagentsApi.transcript>[1] = null
    async function tail() {
      try {
        const page = await subagentsApi.transcript({ conversationId, agentId: id, expectedGeneration: generation }, cursor)
        if (cancelled || page.id !== id || page.generation !== generation) return
        cursor = page.cursor
        if (page.reset || page.entries.length) {
          setEntries(previous => {
            const retained = page.reset ? [] : previous
            const known = new Set(retained.map(entry => entry.id))
            return [...retained, ...page.entries.filter(entry => !known.has(entry.id))]
          })
        }
        setLoaded(!page.hasMore)
        setError('')
        timer = setTimeout(() => void tail(), page.hasMore ? 0 : 500)
      } catch (error) {
        if (!cancelled) setError(errorText(error))
      }
    }
    void tail()
    return () => { cancelled = true; clearTimeout(timer) }
  }, [conversationId, id, generation, retry])
  useEffect(() => {
    if (!anchorAvailable || !anchor.current) return
    follow.current = false
    anchor.current.scrollIntoView?.({ block: 'center' })
    anchor.current.focus({ preventScroll: true })
  }, [anchorAvailable, entryId])
  useLayoutEffect(() => {
    const node = scroll.current
    if (node && follow.current && !anchorAvailable) node.scrollTop = node.scrollHeight
  }, [entries, anchorAvailable])

  const assignment = conversation.some(entry => entry.role === 'user') ? null
    : entries.find(entry => entry.kind === 'init')?.content.split('\n').slice(1).join('\n')
  return <div ref={scroll} className="kv-agent-panel-scroll custom-scrollbar space-y-4" onScroll={event => {
    const node = event.currentTarget
    follow.current = node.scrollHeight - node.scrollTop - node.clientHeight < 48
  }}>
    {origin}
    {assignment?.trim() && <div className="kv-agent-chat-user"><ChatMarkdown content={assignment} /></div>}
    {groups.map(group => {
      const rows = group.map(entry => {
        const tool = transcriptTool(entry)
        return <article key={entry.id} ref={entry.id === entryId ? anchor : undefined}
          tabIndex={entry.id === entryId ? -1 : undefined}
          className={tool ? 'flex items-center gap-2 break-all text-xs text-[var(--text-muted)]'
            : entry.role === 'user' ? 'kv-agent-chat-user' : 'min-w-0'}>
          {tool ? <><Wrench size={13} className="shrink-0" aria-hidden="true" />{tool}</>
            : entry === selected && selectedLabel ? <p className="text-xs text-[var(--text-muted)]">{selectedLabel}</p>
              : entry.role === 'irc' ? <p className="whitespace-pre-wrap break-words text-sm">{entry.content}</p>
                : <ChatMarkdown content={entry.role === 'user' ? entry.content.replace(/^Complete assignment thoroughly:\s+/, '') : entry.content} />}
        </article>
      })
      return transcriptTool(group[0]) ? <details key={group[0].id} className="group/work" open={group.some(entry => entry.id === entryId)}>
        <summary className="kv-agent-list-row list-none text-[var(--text-muted)]">
          <ChevronRight size={14} className="shrink-0 transition-transform group-open/work:rotate-90" aria-hidden="true" />
          Work · {group.length}
        </summary>
        <div className="space-y-3 px-2 py-2">{rows}</div>
      </details> : rows
    })}
    {!error && (!loaded || (conversation.length === 0 && !assignment?.trim())) && <p role="status" className="text-sm text-[var(--text-muted)]">
      {!loaded ? zh ? '正在加载…' : 'Loading…'
        : agent.status === 'running' ? zh ? '等待子代理回复…' : 'Waiting for a reply…'
          : zh ? '暂无对话记录' : 'No conversation history'}
    </p>}
    {error && <div role="alert" className="space-y-2 py-3 text-xs"><p className="break-words">{error}</p>
      <Button size="sm" onClick={() => setRetry(value => value + 1)}>{zh ? '重试读取' : 'Retry transcript'}</Button>
    </div>}
  </div>
}

function transcriptTool(entry: SubagentTranscriptEntry): string {
  if (entry.role !== 'tool' || !/-tool-\d+$/.test(entry.id)) return ''
  const name = entry.content.split('\n', 1)[0]
  return /^[\w:.-]+$/.test(name) ? name.replace(/^native__/, '') : ''
}

function transcriptLifecycleLabel(entry: SubagentTranscriptEntry, zh: boolean) {
  if (entry.kind === 'compaction') return lifecycleLabel('compaction', zh)
  if (entry.kind !== 'notice') return
  const event = parsedRecord(entry.content)
  if (event.type === 'turn_start') return lifecycleLabel('turn_start', zh)
  if (event.type === 'turn_end') {
    return lifecycleLabel(text(record(event.progress).status), zh) ?? lifecycleLabel('turn_end', zh)
  }
}
