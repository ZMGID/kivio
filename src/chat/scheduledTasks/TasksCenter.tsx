import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { MessageSquarePlus, Plus, Upload } from 'lucide-react'
import { api } from '../../api/tauri'
import type { AutomationMeta } from '../../api/automationContracts'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { AutomationCenter } from '../automation/AutomationCenter'
import { automationApi } from '../automation/api'
import { getScheduleRoute, scheduleRunsHash, setHash, workspaceBoardHash, type ScheduleRoute } from '../chatRoutes'
import { useTauriEvent } from '../hooks/useTauriEvent'
import type { RunInteractionSnapshot } from '../runInteractionInbox'
import type { ChatProject } from '../types'
import { ScheduledTasksCenter } from './ScheduledTasksCenter'
import type { RegisterTaskLeaveGuard } from './ScheduledTaskEditor'
import { WorkspaceBoardPanel } from './WorkspaceBoardPanel'
import { useScheduledTasks } from './useScheduledTasks'
import '../market/market.css'
import './tasks.css'

const TASKS_HEADER_TABS = ['schedules', 'automations', 'runs', 'workspaces'] as const
type TasksHeaderTab = (typeof TASKS_HEADER_TABS)[number]
const NO_ACTIVE_CONVERSATIONS: ReadonlySet<string> = new Set()

function tasksTabHash(tab: TasksHeaderTab): string {
  if (tab === 'workspaces') return workspaceBoardHash()
  return tab === 'runs' ? scheduleRunsHash() : `#chat/${tab}`
}

export function TasksCenter({ tab, onOpenConversation, onCreateByChat, registerLeaveGuard, titlebarHost = null,
  workspaceRefreshKey = 0, activeConversationIds = NO_ACTIVE_CONVERSATIONS, waitingConversations, onNewProjectChat,
}: {
  tab: 'schedules' | 'automations'
  onOpenConversation: (id: string) => void
  onCreateByChat: (prompt: string) => void
  registerLeaveGuard?: RegisterTaskLeaveGuard
  titlebarHost?: HTMLDivElement | null
  workspaceRefreshKey?: number
  activeConversationIds?: ReadonlySet<string>
  waitingConversations?: RunInteractionSnapshot['waitingConversations']
  onNewProjectChat: (project: ChatProject) => void
}) {
  const t = useT()
  const { tasks } = useScheduledTasks()
  const [scheduleRoute, setScheduleRoute] = useState<ScheduleRoute>(() => getScheduleRoute())
  const [automations, setAutomations] = useState<AutomationMeta[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const loadGeneration = useRef(0)
  useEffect(() => {
    const sync = () => setScheduleRoute(getScheduleRoute())
    window.addEventListener('hashchange', sync)
    return () => window.removeEventListener('hashchange', sync)
  }, [])
  const reloadAutomations = useCallback(async () => {
    const generation = ++loadGeneration.current
    try {
      const items = await automationApi.list()
      if (generation !== loadGeneration.current) return
      setAutomations(items)
      setError('')
    } catch (err) {
      if (generation === loadGeneration.current) setError(String(err))
    } finally {
      if (generation === loadGeneration.current) setLoading(false)
    }
  }, [])
  useEffect(() => {
    void reloadAutomations()
    return () => { loadGeneration.current += 1 }
  }, [reloadAutomations])
  useTauriEvent(api.onAutomationChanged, () => { void reloadAutomations() }, [])
  useTauriEvent(api.onAutomationRun, (event) => {
    if (event.kind === 'run_started' || event.kind === 'run_finished') {
      void reloadAutomations()
    }
  }, [])

  const activeTab = tab === 'schedules' && (scheduleRoute.view === 'runs' || scheduleRoute.view === 'workspaces')
    ? scheduleRoute.view
    : tab
  const tabLabels: Record<TasksHeaderTab, string> = {
    schedules: t.chatNavSchedules,
    automations: t.chatNavAutomations,
    runs: t.chatSchedulesViewRuns,
    workspaces: t.chatWorkspaceBoard,
  }

  const shell = (body: ReactNode, actions: ReactNode) => (
    <section className="kv kv-tasks assistant-center-root" data-task-tab={activeTab}>
      <header className="kv-tasks-header">
        <div className="kv-tasks-header-inner">
          <div className="kv-tasks-heading">
            <div className="kv-tasks-heading-title" data-tauri-drag-region="false">
              <h1>{t.chatNavTasks}</h1>
              <div className="kv-plugin-segments" role="tablist" aria-label={t.chatNavTasks}>
                {TASKS_HEADER_TABS.map(value => {
                  const selected = activeTab === value
                  const count = value === 'schedules'
                    ? tasks?.length ?? '—'
                    : value === 'automations'
                      ? (loading ? '—' : automations.length)
                      : null
                  return (
                    <button
                      key={value}
                      id={`tasks-tab-${value}`}
                      type="button"
                      role="tab"
                      className="kv-plugin-segment"
                      aria-current={selected ? 'page' : undefined}
                      aria-selected={selected}
                      aria-controls="tasks-panel"
                      tabIndex={selected ? 0 : -1}
                      onClick={() => setHash(tasksTabHash(value))}
                      onKeyDown={event => {
                        if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
                        event.preventDefault()
                        const idx = TASKS_HEADER_TABS.indexOf(activeTab)
                        const next = event.key === 'Home'
                          ? TASKS_HEADER_TABS[0]
                          : event.key === 'End'
                            ? TASKS_HEADER_TABS[TASKS_HEADER_TABS.length - 1]
                            : TASKS_HEADER_TABS[(idx + (event.key === 'ArrowRight' ? 1 : -1) + TASKS_HEADER_TABS.length) % TASKS_HEADER_TABS.length]
                        setHash(tasksTabHash(next))
                        document.getElementById(`tasks-tab-${next}`)?.focus()
                      }}
                    >
                      {tabLabels[value]}
                      {count !== null && (
                        <span className="kv-plugin-segment-count">{count}</span>
                      )}
                    </button>
                  )
                })}
              </div>
            </div>
            <div className="kv-tasks-actions" data-tauri-drag-region="false">{actions}</div>
          </div>
        </div>
      </header>
      <div id="tasks-panel" role="tabpanel" aria-labelledby={`tasks-tab-${activeTab}`} className="flex min-h-0 flex-1 flex-col">
        {body}
      </div>
    </section>
  )

  const createByChatPrompt = () => onCreateByChat(tab === 'schedules' ? t.chatSchedulesChatPrompt : t.chatAutomationChatPrompt)
  const createByChat = (
    <Button variant="primary" onClick={createByChatPrompt}>
      <MessageSquarePlus size={14} strokeWidth={1.75} />
      {t.chatTasksCreateByChat}
    </Button>
  )

  if (activeTab === 'workspaces') {
    return shell(<WorkspaceBoardPanel
      refreshKey={workspaceRefreshKey}
      activeConversationIds={activeConversationIds}
      waitingConversations={waitingConversations}
      onOpenConversation={onOpenConversation}
      onNewProjectChat={onNewProjectChat}
    />, null)
  }

  return tab === 'automations'
    ? <AutomationCenter items={automations} loading={loading} listError={error} onReload={reloadAutomations} onCreateByChat={createByChatPrompt} titlebarHost={titlebarHost}
      renderList={(body, actions) => shell(body, <>
        <Button variant="ghost" onClick={actions.onImport}><Upload size={14} strokeWidth={1.75} />{t.chatAutomationImport}</Button>
        <Button onClick={actions.onCreate}><Plus size={14} strokeWidth={1.75} />{t.chatTasksCreateManually}</Button>
        {createByChat}
      </>)} />
    : <ScheduledTasksCenter onOpenConversation={onOpenConversation} onCreateByChat={createByChatPrompt} registerLeaveGuard={registerLeaveGuard}
      renderList={(body, onCreate) => shell(body, <>
        <Button onClick={onCreate}><Plus size={14} strokeWidth={1.75} />{t.chatTasksCreateManually}</Button>
        {createByChat}
      </>)} />
}
