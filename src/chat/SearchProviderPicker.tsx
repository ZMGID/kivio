// 输入栏的「搜索供应商」选择器：一个显示当前生效搜索源的小胶囊 + 分组列表浮层。
// 选择写进本对话（Conversation.webSearchProviders），换对话后自然回落设置默认。
import { memo, useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from 'react'
import { Check, Globe, Search } from 'lucide-react'
import type { WebSearchConfig, WebSearchProviderId } from '../api/tauri'
import { useT } from '../components/i18n'
import { isProviderConfigured, providerSupportsFetch } from '../settings/public/webSearch'
import type { WebSearchProviderOverride } from './types'
import { usePopoverMaxHeight } from './usePopoverMaxHeight'
import { usePopoverMenu } from './usePopoverMenu'

/** 后端 `settings.lens.webSearch.provider` 的全部枚举值 + 展示名（与设置页「网络搜索」一致）。 */
const SEARCH_PROVIDERS: ReadonlyArray<{ id: WebSearchProviderId; label: string }> = [
  { id: 'tavily', label: 'Tavily' },
  { id: 'exa', label: 'Exa' },
  { id: 'exa_mcp', label: 'ExaMCP' },
  { id: 'serper', label: 'Serper' },
  { id: 'brave', label: 'Brave' },
  { id: 'bocha', label: 'Bocha' },
  { id: 'zhipu', label: 'Zhipu' },
  { id: 'deepseek', label: 'DeepSeek' },
  { id: 'grok', label: 'Grok' },
  { id: 'ollama', label: 'Ollama' },
  { id: 'tinyfish', label: 'TinyFish' },
  { id: 'tinyfish_mcp', label: 'TinyFishMCP' },
  { id: 'kimi', label: 'Kimi' },
  { id: 'searxng', label: 'SearXNG' },
  { id: 'keenable', label: 'Keenable' },
  { id: 'specstream', label: 'SpecStream' },
  { id: 'sofya', label: 'Sofya' },
]

const PROVIDER_LABELS = new Map(SEARCH_PROVIDERS.map(({ id, label }) => [id, label]))

function webSearchProviderLabel(id: WebSearchProviderId): string {
  return PROVIDER_LABELS.get(id) ?? id
}

/** 本对话生效的搜索源：会话覆盖优先，否则设置默认。 */
function effectiveWebSearchProvider(
  webSearch: WebSearchConfig | undefined,
  override: WebSearchProviderOverride | null | undefined,
): WebSearchProviderId {
  return override?.provider ?? webSearch?.provider ?? 'tavily'
}

/** 只带上非空字段：两个字段都没有 = `{}` = 后端清除整个覆盖、回退设置默认。 */
function overrideOf(
  provider: WebSearchProviderId | null | undefined,
  fetchProvider: WebSearchProviderId | null | undefined,
): WebSearchProviderOverride {
  return {
    ...(provider ? { provider } : {}),
    ...(fetchProvider ? { fetchProvider } : {}),
  }
}

function OptionRow({
  label,
  checked,
  onSelect,
  icon,
}: {
  label: string
  checked: boolean
  onSelect: () => void
  icon?: ReactNode
}) {
  return (
    <button
      type="button"
      role="option"
      aria-selected={checked}
      onClick={onSelect}
      className={`kv-menu-row transition-colors ${
        checked ? 'bg-neutral-100 font-medium text-neutral-900' : 'text-neutral-700 hover:bg-neutral-50'
      }`}
    >
      {icon && <span className="grid size-4 shrink-0 place-items-center text-neutral-500">{icon}</span>}
      <span className="min-w-0 flex-1 truncate">{label}</span>
      {checked && <Check size={13} strokeWidth={2.25} className="shrink-0 text-success" />}
    </button>
  )
}

export interface SearchProviderPickerProps {
  /** 设置里的全局默认（settings.lens.webSearch）；缺省时按 Tavily 展示、列表只剩提示行。 */
  webSearch?: WebSearchConfig
  /** 本对话的覆盖；null/缺省 = 跟随设置默认。 */
  override?: WebSearchProviderOverride | null
  /** 传 `{}` 表示清除覆盖、回退设置默认。 */
  onSelect?: (next: WebSearchProviderOverride) => void | Promise<void>
  /** footer：朝上；inline（空对话欢迎页）：朝下。 */
  placement?: 'up' | 'down'
  disabled?: boolean
}

/** 「优化问题」按钮旁的搜索源选择胶囊。 */
export const SearchProviderPicker = memo(function SearchProviderPicker({
  webSearch,
  override = null,
  onSelect,
  placement = 'up',
  disabled = false,
}: SearchProviderPickerProps) {
  const t = useT()
  const [open, setOpen] = useState(false)
  const rootRef = useRef<HTMLDivElement>(null)
  const popoverRef = useRef<HTMLDivElement>(null)
  const listId = useId()
  usePopoverMenu(open, () => setOpen(false), popoverRef)
  const maxH = usePopoverMaxHeight(open, popoverRef, placement === 'down' ? 'down' : 'up', 320)

  // 点外部关闭；根容器包住触发按钮与浮层，行内点击交给行自己处理（避免 mousedown
  // 先把浮层卸掉、click 落到已移除的节点上）。
  useEffect(() => {
    if (!open) return
    const onDown = (event: MouseEvent) => {
      if (rootRef.current?.contains(event.target as Node)) return
      setOpen(false)
    }
    document.addEventListener('mousedown', onDown)
    return () => document.removeEventListener('mousedown', onDown)
  }, [open])

  const searchable = useMemo(
    () => SEARCH_PROVIDERS.filter((provider) => isProviderConfigured(webSearch, provider.id)),
    [webSearch],
  )
  const fetchable = useMemo(
    () => searchable.filter((provider) => providerSupportsFetch(provider.id)),
    [searchable],
  )

  const effectiveProvider = effectiveWebSearchProvider(webSearch, override)
  const overrideActive = Boolean(override?.provider || override?.fetchProvider)
  // 会话里的搜索源覆盖按「显式覆盖」判断：点当前覆盖项 = 取消覆盖，回到跟随设置。
  const explicitProvider = override?.provider ?? null
  const explicitFetch = override?.fetchProvider ?? null

  const commit = useCallback((next: WebSearchProviderOverride) => {
    setOpen(false)
    void onSelect?.(next)
  }, [onSelect])

  const selectSearch = useCallback((id: WebSearchProviderId) => {
    if (explicitProvider === id) {
      commit(overrideOf(null, explicitFetch))
      return
    }
    // 没有覆盖时点当前默认项是一个空操作：既没换源，也不该多出一个假覆盖。
    if (!explicitProvider && id === effectiveProvider) {
      setOpen(false)
      return
    }
    commit(overrideOf(id, explicitFetch))
  }, [commit, effectiveProvider, explicitFetch, explicitProvider])

  const selectFetch = useCallback((id: WebSearchProviderId | null) => {
    if ((explicitFetch ?? null) === id) {
      commit(overrideOf(explicitProvider, null))
      return
    }
    commit(overrideOf(explicitProvider, id))
  }, [commit, explicitFetch, explicitProvider])

  const placementClass = placement === 'down' ? 'top-full mt-1.5' : 'bottom-full mb-1.5'
  const popoverOrigin = placement === 'down' ? 'top left' : 'bottom left'

  return (
    <div ref={rootRef} className="relative flex min-w-0 shrink-0 items-center" data-tauri-drag-region="false">
      <button
        type="button"
        onClick={() => setOpen((previous) => !previous)}
        onMouseDown={(event) => event.preventDefault()}
        disabled={disabled}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-controls={open ? listId : undefined}
        aria-label={t.chatSearchProvider}
        title={overrideActive ? t.chatSearchProviderReset : t.chatSearchProvider}
        className={`inline-flex h-[28px] max-w-[116px] items-center gap-1 rounded-full px-2 text-[12px] font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-neutral-300/60 disabled:cursor-default disabled:opacity-50 dark:focus-visible:ring-neutral-600 ${
          open
            ? 'bg-neutral-200 text-neutral-800'
            : overrideActive
              ? 'text-success hover:bg-neutral-100'
              : 'text-neutral-500 hover:bg-neutral-100'
        }`}
      >
        <Globe size={14} strokeWidth={1.75} className="shrink-0" />
        <span className="min-w-0 truncate">{webSearchProviderLabel(effectiveProvider)}</span>
      </button>

      {open && (
        <div
          ref={popoverRef}
          id={listId}
          role="listbox"
          aria-label={t.chatSearchProvider}
          className={`chat-motion-popover chat-popover-scroll absolute left-0 z-50 w-[min(232px,calc(100vw-24px))] overflow-y-auto kv-menu ${placementClass}`}
          style={{ ['--chat-popover-origin' as string]: popoverOrigin, maxHeight: maxH }}
          data-tauri-drag-region="false"
        >
          {searchable.length === 0 ? (
            <div className="px-2.5 py-3 text-center text-[11px] leading-relaxed text-neutral-500">
              {t.chatSearchProviderNoneConfigured}
            </div>
          ) : (
            <>
              <div role="group" aria-label={t.chatSearchProviderSearchGroup}>
                <div className="kv-menu-label" aria-hidden="true">{t.chatSearchProviderSearchGroup}</div>
                {searchable.map((provider) => (
                  <OptionRow
                    key={provider.id}
                    label={provider.label}
                    checked={effectiveProvider === provider.id}
                    onSelect={() => selectSearch(provider.id)}
                  />
                ))}
              </div>
              {fetchable.length > 0 && (
                <div role="group" aria-label={t.chatSearchProviderFetchGroup}>
                  <div className="kv-menu-label" aria-hidden="true">{t.chatSearchProviderFetchGroup}</div>
                  <OptionRow
                    label={t.chatSearchProviderDefaultFetch}
                    checked={explicitFetch === null}
                    onSelect={() => selectFetch(null)}
                    icon={<Search size={13} strokeWidth={1.75} />}
                  />
                  {fetchable.map((provider) => (
                    <OptionRow
                      key={provider.id}
                      label={provider.label}
                      checked={explicitFetch === provider.id}
                      onSelect={() => selectFetch(provider.id)}
                    />
                  ))}
                </div>
              )}
            </>
          )}

          {overrideActive && (
            <>
              <div className="kv-menu-sep" />
              <OptionRow
                label={t.chatSearchProviderFollowSettings}
                checked={false}
                onSelect={() => commit({})}
                icon={<Globe size={13} strokeWidth={1.75} />}
              />
            </>
          )}
        </div>
      )}
    </div>
  )
})
