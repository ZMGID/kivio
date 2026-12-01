import { useRef, useState } from 'react'
import { Eye, EyeOff, GripVertical, Plus, Trash2 } from 'lucide-react'
import { api, providerAuthenticationReady, type ModelProvider } from '../api/tauri'
import { Button, IconButton } from '../components/Button'
import type { I18n, Lang } from '../components/i18n'
import { usePointerReorder } from '../utils/pointerReorder'
import { FieldBlock, Input, Toggle } from './public/controls'
import { PROVIDER_PRESETS } from './providerPresets'

export function ProviderKeyList({ provider, t, lang, onUpdateProvider }: {
  provider: ModelProvider
  t: I18n
  lang: Lang
  onUpdateProvider: (id: string, patch: Partial<ModelProvider>) => void
}) {
  const zh = lang === 'zh'
  const listRef = useRef<HTMLDivElement>(null)
  const [revealed, setRevealed] = useState(new Map<number, string>())
  const keys = provider.apiKeys.length ? provider.apiKeys : ['']
  const rows = keys.map((value, i) => ({ value, enabled: !provider.disabledKeyIndices?.includes(i) }))
  const ids = rows.map((_, i) => String(i))
  const writeRows = (next: typeof rows) => onUpdateProvider(provider.id, {
    apiKeys: next.map(row => row.value),
    disabledKeyIndices: next.flatMap((row, i) => row.enabled ? [] : [i]),
  })
  const move = (from: number, to: number) => {
    if (from === to || to < 0 || to >= rows.length) return
    const next = [...rows]
    next.splice(to, 0, ...next.splice(from, 1))
    setRevealed(new Map())
    writeRows(next)
  }
  const { startDrag, itemTransform, draggingId } = usePointerReorder({
    ids, listRef, itemSelector: '.kv-provider-key-row', rowGap: 8,
    onReorder: (from, to) => move(Number(from), Number(to)),
  })
  const preset = PROVIDER_PRESETS.find(p => p.baseUrl === provider.baseUrl && p.apiKeyUrl)
  const apiKeyUrl = preset?.apiKeyUrl
  return (
    <FieldBlock label={t.apiKey} description={rows.length > 1 ? t.apiKeysHint : (!keys[0].trim() ? t.apiKeyOptional : undefined)}>
      <div ref={listRef} className="flex flex-col gap-2">
        {rows.map(({ value, enabled }, i) => {
          const visible = revealed.get(i) === value
          const label = `Key ${i + 1}`
          return (
            <div key={i} className="kv-provider-key-row flex items-center gap-2" style={{
              transform: itemTransform(i),
              position: 'relative', zIndex: draggingId === ids[i] ? 1 : undefined,
            }}>
              {rows.length > 1 && <IconButton size="xs" variant="ghost" className="touch-none cursor-grab"
                label={zh ? `调整 ${label} 优先级（拖动或按上下方向键）` : `Reorder ${label} (drag or use arrow keys)`}
                onPointerDown={event => startDrag(event, ids[i], i)}
                onKeyDown={event => {
                  if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return
                  event.preventDefault()
                  const to = i + (event.key === 'ArrowUp' ? -1 : 1)
                  move(i, to)
                  listRef.current?.children[to]?.querySelector('button')?.focus()
                }}>
                <GripVertical size={14} />
              </IconButton>}
              <span className="kv-row-desc shrink-0 tabular-nums">{label}</span>
              <div className="relative min-w-0 flex-1">
                <Input className="peer w-full" type={visible ? 'text' : 'password'} mono
                  aria-label={label} value={value} placeholder="sk-…" autoComplete="off" spellCheck={false}
                  onChange={text => {
                    if (visible) setRevealed(new Map(revealed).set(i, text))
                    if (!text.trim() && !enabled) {
                      writeRows(rows.map((row, j) => i === j ? { value: text, enabled: true } : row))
                    } else {
                      onUpdateProvider(provider.id, { apiKeys: keys.map((key, j) => i === j ? text : key) })
                    }
                  }} />
                {!visible && value.length >= 12 && <span aria-hidden="true"
                  className="pointer-events-none absolute inset-y-1 right-1 flex items-center bg-[var(--bg-input)] px-2 font-mono text-[var(--text-muted)] peer-focus:hidden">
                  ···{value.slice(-4)}
                </span>}
              </div>
              <IconButton size="xs" variant="ghost" label={visible ? (zh ? '隐藏密钥' : 'Hide key') : (zh ? '显示密钥' : 'Show key')}
                onClick={() => {
                  const next = new Map(revealed)
                  if (visible) next.delete(i)
                  else next.set(i, value)
                  setRevealed(next)
                }}>
                {visible ? <EyeOff size={14} /> : <Eye size={14} />}
              </IconButton>
              <Toggle ariaLabel={zh ? `启用 ${label}` : `Enable ${label}`} checked={enabled && Boolean(value.trim())} disabled={!value.trim()}
                onChange={checked => writeRows(rows.map((row, j) => i === j ? { ...row, enabled: checked } : row))} />
              {rows.length > 1 && <IconButton variant="danger" size="xs" label={t.removeKey}
                onClick={() => {
                  setRevealed(new Map())
                  writeRows(rows.filter((_, j) => i !== j))
                }}>
                <Trash2 size={12} />
              </IconButton>}
            </div>
          )
        })}
      </div>
      {!providerAuthenticationReady(provider) && <p className="kv-row-desc mt-2" role="status">{t.apiKeysAllOff}</p>}
      <div className="mt-2 flex flex-wrap items-center gap-3">
        <Button size="sm" onClick={() => onUpdateProvider(provider.id, { apiKeys: [...keys, ''] })}>
          <Plus size={12} />{t.addKey}
        </Button>
        {preset && apiKeyUrl && <button type="button" className="kv-provider-link"
          onClick={() => void api.openExternal(apiKeyUrl)}>
          {zh ? `获取 ${preset.name} API Key ↗` : `Get ${preset.name} API key ↗`}
        </button>}
      </div>
    </FieldBlock>
  )
}
