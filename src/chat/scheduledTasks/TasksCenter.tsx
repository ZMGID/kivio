import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react'
import { MessageSquarePlus, Plus, Upload } from 'lucide-react'
import { api } from '../../api/tauri'
import type { AutomationMeta } from '../../api/automationContracts'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { AutomationCenter } from '../automation/AutomationCenter'
import { automationApi } from '../automation/api'
import { setHash } from '../chatRoutes'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { ScheduledTasksCenter } from './ScheduledTasksCenter'
import type { RegisterTaskLeaveGuard } from './ScheduledTaskEditor'
import { useScheduledTasks } from './useScheduledTasks'
import '../market/market.css'
import './tasks.css'

export function TasksCenter({ tab, onOpenConversation, onCreateByChat, registerLeaveGuard, titlebarHost = null }: {
  tab: 'schedules' | 'automations'
  onOpenConversation: (id: string) => void
  onCreateByChat: (prompt: string) => void
  registerLeaveGuard?: RegisterTaskLeaveGuard
  titlebarHost?: HTMLDivElement | null
}) {
  const t = useT()
  const { tasks } = useScheduledTasks()
  const [automations, setAutomations] = useState<AutomationMeta[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const loadGeneration = useRef(0)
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
    let disposed = false
    let unlisten: (() => void) | undefined
    const load = () => { if (!disposed) void reloadAutomations() }
    void api.onAutomationRun((event) => {
      if (event.kind === 'run_started' || event.kind === 'run_finished') load()
    }).then((dispose) => {
      if (disposed) { dispose(); return }
      unlisten = dispose
      load()
    }).catch(load)
    return () => {
      disposed = true
      loadGeneration.current += 1
      unlisten?.()
    }
  }, [reloadAutomations])
  useTauriEvent(api.onAutomationChanged, () => { void reloadAutomations() }, [])

  const shell = (body: ReactNode, actions: ReactNode) => (
    <section className="kv kv-tasks assistant-center-root">
      <header className="kv-tasks-header">
        <div className="kv-tasks-header-inner">
          <div className="kv-tasks-heading">
            <div className="kv-tasks-heading-title" data-tauri-drag-region="false">
              <h1>{t.chatNavTasks}</h1>
              <div className="kv-plugin-segments" role="tablist" aria-label={t.chatNavTasks}>
                {(['schedules', 'automations'] as const).map(value => (
                  <button
                    key={value}
                    id={`tasks-tab-${value}`}
                    type="button"
                    role="tab"
                    className="kv-plugin-segment"
                    aria-current={tab === value ? 'page' : undefined}
                    aria-selected={tab === value}
                    aria-controls="tasks-panel"
                    tabIndex={tab === value ? 0 : -1}
                    onClick={() => setHash(`#chat/${value}`)}
                    onKeyDown={event => {
                      if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return
                      event.preventDefault()
                      const next = event.key === 'Home' ? 'schedules' : event.key === 'End' ? 'automations' : tab === 'schedules' ? 'automations' : 'schedules'
                      setHash(`#chat/${next}`)
                      document.getElementById(`tasks-tab-${next}`)?.focus()
                    }}
                  >
                    {value === 'schedules' ? t.chatNavSchedules : t.chatNavAutomations}
                    <span className="kv-plugin-segment-count">
                      {value === 'schedules' ? tasks?.length ?? '—' : loading ? '—' : automations.length}
                    </span>
                  </button>
                ))}
              </div>
            </div>
            <div className="kv-tasks-actions" data-tauri-drag-region="false">{actions}</div>
          </div>
        </div>
      </header>
      <div id="tasks-panel" role="tabpanel" aria-labelledby={`tasks-tab-${tab}`} className="flex min-h-0 flex-1 flex-col">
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
