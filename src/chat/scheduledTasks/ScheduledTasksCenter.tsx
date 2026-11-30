import { useEffect, useRef, useState, type ReactNode } from 'react'
import { createPortal } from 'react-dom'
import { AlertCircle, ArrowUpRight, CalendarCheck, Clock, History, MessageSquarePlus, MoreHorizontal, Play, Plus, SquarePen, Trash2 } from 'lucide-react'
import { api } from '../../api/tauri'
import type { ScheduleRule, ScheduledTask } from '../../api/scheduledTaskContracts'
import { ErrorNotice } from '../../components/AppNotice'
import { Button, IconButton } from '../../components/Button'
import { confirmDialog } from '../../components/dialogQueue'
import { useLang, useT } from '../../components/i18n'
import { Toggle } from '../../settings/public/controls'
import { chatApi } from '../api'
import { conversationHash } from '../chatRoutes'
import { usePopoverMenu } from '../usePopoverMenu'
import { useClampedMenuPosition } from '../useClampedMenuPosition'
import { ScheduledTaskEditor, type RegisterTaskLeaveGuard } from './ScheduledTaskEditor'
import { formatScheduleTime, friendlyScheduleTime, scheduleSummary, scheduledConversationCli, scheduleTimezone } from './scheduleSummary'
import { useScheduledTasks } from './useScheduledTasks'


function TaskMenu({ anchor, busy, onAction, onClose }: {
  anchor: { left: number; top: number }
  busy: boolean
  onAction: (action: 'run' | 'edit' | 'history' | 'conversation' | 'delete') => void
  onClose: () => void
}) {
  const t = useT()
  const ref = useRef<HTMLDivElement>(null)
  usePopoverMenu(true, onClose, ref)
  const position = useClampedMenuPosition(ref, anchor)
  useEffect(() => {
    const closeOutside = (event: PointerEvent) => { if (!ref.current?.contains(event.target as Node)) onClose() }
    window.addEventListener('pointerdown', closeOutside)
    return () => window.removeEventListener('pointerdown', closeOutside)
  }, [onClose])
  const items = [
    { action: 'run' as const, label: t.chatSchedulesRunNow, Icon: Play },
    { action: 'edit' as const, label: t.chatSchedulesEdit, Icon: SquarePen },
    { action: 'history' as const, label: t.chatSchedulesHistory, Icon: History },
    { action: 'conversation' as const, label: t.chatSchedulesOpenConversation, Icon: ArrowUpRight },
    { action: 'delete' as const, label: t.dialogDelete, Icon: Trash2 },
  ]
  return createPortal(<div ref={ref} role="menu" className="kv-menu chat-motion-popover fixed z-[200] min-w-[176px]" style={position}>
    {items.map(({ action, label, Icon }) => <button key={action} type="button" role="menuitem" disabled={busy && (action === 'run' || action === 'delete')}
      className={`kv-menu-item ${action === 'delete' ? 'kv-menu-item--danger border-t border-[var(--theme-surface-border)]' : ''}`}
      onClick={() => { onClose(); onAction(action) }}><Icon strokeWidth={1.75} />{label}</button>)}
  </div>, document.body)
}

export function ScheduledTasksCenter({ onOpenConversation, onCreateByChat, renderList, registerLeaveGuard }: {
  onOpenConversation: (id: string) => void
  onCreateByChat: () => void
  renderList: (body: ReactNode, onCreate: () => void) => ReactNode
  registerLeaveGuard?: RegisterTaskLeaveGuard
}) {
  const t = useT()
  const lang = useLang()
  const { tasks, liveRuns, error: loadError } = useScheduledTasks()
  const [editor, setEditor] = useState<{ task: ScheduledTask | null; template?: { name: string; prompt: string; schedule: ScheduleRule }; initialTab?: 'settings' | 'history' } | null>(null)
  const [menu, setMenu] = useState<{ task: ScheduledTask; left: number; top: number } | null>(null)
  const [destinations, setDestinations] = useState<Record<string, { title: string; cli: string } | null>>({})
  const [destinationError, setDestinationError] = useState('')
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    if (!tasks) return
    let cancelled = false
    const ids = [...new Set(tasks.map(task => task.conversationId))]
    void chatApi.getConversationSummaries(ids).then(items => {
      if (cancelled) return
      const next: typeof destinations = Object.fromEntries(ids.map(id => [id, null]))
      for (const item of items) next[item.id] = { title: item.title, cli: scheduledConversationCli(item) }
      setDestinations(next)
      setDestinationError('')
    }).catch(err => { if (!cancelled) setDestinationError(String(err)) })
    return () => { cancelled = true }
  }, [tasks])

  const mutate = async (id: string, action: () => Promise<unknown>) => {
    setBusy(id)
    setError('')
    try { await action() }
    catch (err) { setError(String(err)) }
    finally { setBusy(null) }
  }
  const remove = async (task: ScheduledTask) => {
    if (!await confirmDialog({ message: t.chatSchedulesDeleteConfirm.replace('{name}', task.name), confirmLabel: t.dialogDelete, danger: true })) return
    await mutate(task.id, () => api.scheduledTaskDelete(task.id))
  }
  const templates: { name: string; prompt: string; badge: string; schedule: ScheduleRule }[] = [
    { name: t.chatSchedulesTemplateNewsName, prompt: t.chatSchedulesTemplateNews, badge: scheduleSummary({ kind: 'daily', hour: 9, minute: 0 }, t, lang), schedule: { kind: 'daily', hour: 9, minute: 0 } },
    { name: t.chatSchedulesTemplateWeekName, prompt: t.chatSchedulesTemplateWeek, badge: scheduleSummary({ kind: 'weekly', weekdays: [1], hour: 9, minute: 0 }, t, lang), schedule: { kind: 'weekly', weekdays: [1], hour: 9, minute: 0 } },
    { name: t.chatSchedulesTemplateReportName, prompt: t.chatSchedulesTemplateReport, badge: lang === 'zh' ? '工作日 18:00' : 'Weekdays 18:00', schedule: { kind: 'weekly', weekdays: [1, 2, 3, 4, 5], hour: 18, minute: 0 } },
  ]
  const body = <>
    <div className="kv-tasks-scroll custom-scrollbar">
      <div className="kv-tasks-body-inner">
        {(error || loadError || destinationError) && <ErrorNotice message={error || loadError || destinationError} />}
        {!tasks ? (
          <p className="text-[13px] text-[var(--text-muted)]">{t.chatSchedulesLoading}</p>
        ) : tasks.length === 0 ? (
          <div className="kv-tasks-empty-wrap chat-motion-fade-up">
            <div className="kv-tasks-empty">
              <span className="kv-tasks-empty-icon" aria-hidden="true">
                <Clock size={22} strokeWidth={1.6} />
              </span>
              <h2>{t.chatSchedulesEmpty}</h2>
              <p>{t.chatSchedulesEmptyHint}</p>
              <div className="kv-tasks-empty-actions" data-tauri-drag-region="false">
                <Button variant="primary" onClick={onCreateByChat}>
                  <MessageSquarePlus size={14} strokeWidth={1.75} />
                  {t.chatTasksCreateByChat}
                </Button>
                <Button onClick={() => setEditor({ task: null })}>
                  <Plus size={14} strokeWidth={1.75} />
                  {t.chatTasksCreateManually}
                </Button>
              </div>
            </div>
            <section aria-label={t.chatSchedulesTemplatesTitle}>
              <div className="kv-tasks-templates-head">
                <h3>{t.chatSchedulesTemplatesTitle}</h3>
              </div>
              <div className="kv-tasks-templates">
                {templates.map(template => (
                  <button
                    key={template.name}
                    type="button"
                    className="kv-tasks-template-card"
                    onClick={() => setEditor({ task: null, template })}
                  >
                    <span className="kv-tasks-template-top">
                      <span className="kv-tasks-template-badge" title={template.badge}>
                        <Clock size={11} strokeWidth={1.8} aria-hidden="true" />
                        <span className="kv-tasks-template-badge-text">{template.badge}</span>
                      </span>
                      <ArrowUpRight size={14} strokeWidth={1.75} className="kv-tasks-template-arrow" aria-hidden="true" />
                    </span>
                    <span className="kv-tasks-template-title">{template.name}</span>
                    <p className="kv-tasks-template-prompt">{template.prompt}</p>
                  </button>
                ))}
              </div>
            </section>
          </div>
        ) : (
          <ul className="kv-task-list">
            {tasks.map(task => {
              const Icon = task.status === 'completed' ? CalendarCheck : Clock
              const live = liveRuns.get(task.id)
              const running = live?.status === 'running' || live?.status === 'queued' ? live.status : null
              const destination = destinations[task.conversationId]
              const rule = scheduleSummary(task.schedule, t, lang)
              const hasClockTime = task.schedule.kind !== 'interval' && task.schedule.kind !== 'webhook'
              const next = task.status === 'completed' ? t.chatSchedulesCompleted : !task.enabled ? t.chatSchedulesDisabled
                : task.nextRunAt !== null ? `${t.chatSchedulesNextRun} ${friendlyScheduleTime(task.nextRunAt, t, lang)}` : null
              const iconTone = task.status === 'completed' ? 'is-completed' : task.enabled ? 'is-active' : ''
              return (
                <li key={task.id} className={`kv-task-card${!task.enabled ? ' is-paused' : ''}`}>
                  <div className={`kv-task-card-icon ${iconTone}`} aria-hidden="true">
                    <Icon size={17} strokeWidth={1.75} />
                  </div>
                  <div className="kv-task-card-copy">
                    <button type="button" className="kv-task-card-main kv-schedule-edit" aria-label={`${t.chatSchedulesEdit} · ${task.name}`} onClick={() => setEditor({ task })}>
                      <span className="kv-task-card-title-row">
                        <span className="kv-task-card-title">{task.name}</span>
                        {running && (
                          <span className={`kv-task-pill ${running === 'queued' ? 'is-queued' : 'is-running'}`}>
                            <span className="kv-task-pill-dot" aria-hidden="true" />
                            {running === 'queued' ? t.chatSchedulesQueued : t.chatSchedulesRunning}
                          </span>
                        )}
                        {task.lastError && (
                          <span title={task.lastError} className="kv-task-pill is-failed">
                            <AlertCircle size={11} strokeWidth={2} aria-hidden="true" />
                            {t.chatSchedulesFailed}
                          </span>
                        )}
                      </span>
                      <span className="kv-schedule-prompt">{task.prompt}</span>
                    </button>
                    <div className="kv-task-card-meta kv-schedule-details">
                      <span>{rule}{hasClockTime && ` ${scheduleTimezone(task.schedule.kind === 'once' ? task.schedule.at : task.nextRunAt)}`}</span>
                      {next && <span title={formatScheduleTime(task.nextRunAt, lang)}>{next}</span>}
                      {destination !== null ? (
                        <a href={conversationHash(task.conversationId)}
                          title={t.chatSchedulesOpenConversation}
                          aria-label={destination?.title ? `${t.chatSchedulesOpenConversation} · ${destination.title}` : t.chatSchedulesOpenConversation}
                          onClick={event => {
                            event.preventDefault()
                            onOpenConversation(task.conversationId)
                          }}>{destination?.title || t.chatSchedulesOpenConversation}</a>
                      ) : <span>{t.chatSchedulesDeletedConversation}</span>}
                      {destination?.cli && <span>{destination.cli}</span>}
                    </div>
                  </div>
                  <div className="kv-task-card-side">
                    <IconButton
                      size="sm"
                      variant="ghost"
                      className="kv-task-card-reveal"
                      disabled={busy !== null}
                      label={`${t.chatSchedulesRunNow} · ${task.name}`}
                      onClick={() => { void mutate(task.id, () => api.scheduledTaskRunNow(task.id)) }}
                    >
                      <Play size={14} strokeWidth={1.75} />
                    </IconButton>
                    <Toggle
                      checked={task.enabled}
                      disabled={busy !== null}
                      ariaLabel={`${t.chatSchedulesEnabled} · ${task.name}`}
                      onChange={enabled => { void mutate(task.id, () => api.scheduledTaskSetEnabled(task.id, enabled)) }}
                    />
                    <IconButton
                      size="sm"
                      variant="ghost"
                      label={`${t.chatTasksMore} · ${task.name}`}
                      onClick={event => { const rect = event.currentTarget.getBoundingClientRect(); setMenu({ task, left: rect.right - 176, top: rect.bottom + 4 }) }}
                    >
                      <MoreHorizontal size={16} strokeWidth={1.75} />
                    </IconButton>
                  </div>
                </li>
              )
            })}
          </ul>
        )}
      </div>
    </div>
    {editor && <ScheduledTaskEditor task={editor.task} template={editor.template} initialTab={editor.initialTab} registerLeaveGuard={registerLeaveGuard}
      onOpenConversation={onOpenConversation} onClose={() => setEditor(null)} onSaved={() => setEditor(null)} />}
    {menu && <TaskMenu anchor={menu} busy={busy !== null} onClose={() => setMenu(null)} onAction={action => {
      const task = menu.task
      if (action === 'run') void mutate(task.id, () => api.scheduledTaskRunNow(task.id))
      else if (action === 'edit') setEditor({ task })
      else if (action === 'history') setEditor({ task, initialTab: 'history' })
      else if (action === 'delete') void remove(task)
      else onOpenConversation(task.conversationId)
    }} />}
  </>
  return renderList(body, () => setEditor({ task: null }))
}
