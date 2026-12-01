import { useMemo, useState } from 'react'
import { ChevronRight, SearchX, X } from 'lucide-react'
import { Button, IconButton } from '../../components/Button'
import { useLang, useT } from '../../components/i18n'
import { SearchInput } from '../../settings/public/controls'
import { catalogGroups, nodeVisualTone, type NodeCatalogEntry } from './nodeCatalog'

export function AddNodePicker({
  kind,
  presentTypes = [],
  onPick,
  onCancel,
}: {
  kind: 'trigger' | 'action'
  presentTypes?: string[]
  onPick: (entry: NodeCatalogEntry) => void
  onCancel?: () => void
}) {
  const t = useT()
  const english = useLang() === 'en'
  const [query, setQuery] = useState('')
  const title = kind === 'trigger' ? t.chatAutomationAddTrigger : t.chatAutomationWhatNext
  const kicker = kind === 'trigger' ? t.chatAutomationKindTrigger : t.chatAutomationKindAction
  const q = query.trim().toLowerCase()
  const groups = useMemo(() => {
    return catalogGroups(kind, presentTypes).map((group) => ({
      ...group,
      entries: q
        ? group.entries.filter((entry) => {
          const hay = `${entry.label(t)} ${entry.hint(t)}`.toLowerCase()
          return hay.includes(q)
        })
        : group.entries,
    })).filter((group) => group.entries.length > 0)
  }, [kind, presentTypes, q, t])

  return (
    <aside className="kv-automation-picker" aria-label={title}>
      <header className="kv-automation-sheet-top">
        <div className="kv-automation-side-head">
          <div className="min-w-0 flex-1">
            <div className="kv-automation-inspector-kicker">{kicker}</div>
            <h2 className="kv-automation-inspector-title">{title}</h2>
          </div>
          {onCancel ? (
            <IconButton size="xs" variant="ghost" label={t.cancel} onClick={onCancel}>
              <X size={14} />
            </IconButton>
          ) : null}
        </div>
        <SearchInput
          value={query}
          onChange={setQuery}
          placeholder={t.chatAutomationSearchNodes}
          aria-label={t.chatAutomationSearchNodes}
          clearLabel={t.dialogClear}
        />
      </header>
      <div className="kv-automation-picker-scroll custom-scrollbar">
        {groups.length === 0 ? (
          <div className="kv-automation-picker-empty">
            <SearchX size={20} strokeWidth={1.6} aria-hidden />
            <span>{english ? 'No matching nodes' : '没有匹配的节点'}</span>
            {query ? (
              <Button size="sm" variant="ghost" onClick={() => setQuery('')}>
                {t.dialogClear}
              </Button>
            ) : null}
          </div>
        ) : (
          groups.map((group) => (
            <section key={group.id} className="kv-automation-picker-group">
              {kind === 'action' ? (
                <header className="kv-automation-picker-group-head">
                  <h3>{group.title(t)}</h3>
                  <p>{group.hint(t)}</p>
                </header>
              ) : null}
              <div className="kv-automation-picker-list">
                {group.entries.map((entry) => {
                  const Icon = entry.icon
                  const tone = nodeVisualTone(entry.type)
                  return (
                    <button
                      key={entry.type}
                      type="button"
                      className="kv-automation-picker-item"
                      onClick={() => onPick(entry)}
                    >
                      <span className={`kv-automation-tone-badge kv-automation-picker-icon is-tone-${tone}`} aria-hidden>
                        <Icon size={16} strokeWidth={1.75} />
                      </span>
                      <span className="kv-automation-picker-copy">
                        <span className="kv-automation-picker-title">{entry.label(t)}</span>
                        <span className="kv-automation-picker-hint">{entry.hint(t)}</span>
                      </span>
                      <ChevronRight size={14} strokeWidth={2} className="kv-automation-picker-arrow" aria-hidden />
                    </button>
                  )
                })}
              </div>
            </section>
          ))
        )}
      </div>
    </aside>
  )
}
