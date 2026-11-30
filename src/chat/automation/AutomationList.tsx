import { ErrorNotice } from '../../components/AppNotice'
import { Button, IconButton } from '../../components/Button'
import { Toggle } from '../../settings/public/controls'
import { MessageSquarePlus, Plus, Trash2, Workflow } from 'lucide-react'
import { useT } from '../../components/i18n'
import { catalogEntry } from './nodeCatalog'
import type { AutomationMeta } from '../../api/automationContracts'

function triggerLabel(meta: AutomationMeta, t: ReturnType<typeof useT>): string {
  if (!meta.triggerType) return t.chatAutomationNoTrigger
  return catalogEntry(meta.triggerType)?.label(t) ?? meta.triggerType
}

export function AutomationList({
  items,
  loading,
  error,
  onCreate,
  onCreateByChat,
  onOpen,
  onToggle,
  onDelete,
}: {
  items: AutomationMeta[]
  loading: boolean
  error: string
  onCreate: () => void
  onCreateByChat: () => void
  onOpen: (id: string) => void
  onToggle: (id: string, enabled: boolean) => void
  onDelete: (id: string) => void
}) {
  const t = useT()
  return (
    <div className="kv-tasks-scroll custom-scrollbar">
      <div className="kv-tasks-body-inner">
        {error && <ErrorNotice message={error} />}
        {loading && items.length === 0 ? (
          <p className="text-[13px] text-[var(--text-muted)]">{t.chatLoading}</p>
        ) : items.length === 0 ? (
          <div className="kv-tasks-empty chat-motion-fade-up">
            <span className="kv-tasks-empty-icon" aria-hidden="true">
              <Workflow size={22} strokeWidth={1.6} />
            </span>
            <h2>{t.chatAutomationEmpty}</h2>
            <p>{t.chatAutomationEmptyHint}</p>
            <div className="kv-tasks-empty-actions" data-tauri-drag-region="false">
              <Button variant="primary" onClick={onCreateByChat}>
                <MessageSquarePlus size={14} strokeWidth={1.75} />
                {t.chatTasksCreateByChat}
              </Button>
              <Button onClick={onCreate}>
                <Plus size={14} strokeWidth={1.75} />
                {t.chatTasksCreateManually}
              </Button>
            </div>
          </div>
        ) : (
          <ul className="kv-task-list">
            {items.map((item) => {
              const Icon = catalogEntry(item.triggerType ?? '')?.icon ?? Workflow
              return (
                <li key={item.id} className={`kv-task-card${!item.enabled ? ' is-paused' : ''}`}>
                  <button
                    type="button"
                    className="kv-task-card-main"
                    onClick={() => onOpen(item.id)}
                  >
                    <span className={`kv-task-card-icon${item.enabled ? ' is-active' : ''}`}>
                      <Icon size={17} strokeWidth={1.75} />
                    </span>
                    <span className="kv-task-card-copy">
                      <span className="kv-task-card-title-row">
                        <span className="kv-task-card-title">
                          {item.name.trim() || t.chatAutomationUntitled}
                        </span>
                      </span>
                      <span className="kv-task-card-meta">
                        {triggerLabel(item, t)}
                        {' · '}
                        {item.enabled ? t.chatAutomationEnabled : t.chatAutomationDisabled}
                      </span>
                    </span>
                  </button>
                  <div className="kv-task-card-side">
                    <Toggle
                      checked={item.enabled}
                      onChange={(enabled) => onToggle(item.id, enabled)}
                      ariaLabel={t.chatAutomationEnabled}
                    />
                    <IconButton
                      size="sm"
                      variant="ghost"
                      label={t.chatAutomationDelete}
                      onClick={() => onDelete(item.id)}
                    >
                      <Trash2 size={14} strokeWidth={1.75} />
                    </IconButton>
                  </div>
                </li>
              )
            })}
          </ul>
        )}
      </div>
    </div>
  )
}
