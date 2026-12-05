import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type ReactNode,
} from 'react'
import { createPortal } from 'react-dom'
import { Check, ChevronDown, Loader2, Search, Sparkles, X, Zap } from 'lucide-react'
import { concreteCliModelId } from '../../api/cliModelId'
import type { BotRuntimeSelection } from '../../api/botContracts'
import { AgentIcon } from '../../components/AgentIcon'
import { Button } from '../../components/Button'
import { useLang, useT } from '../../components/i18n'
import { providerModelLabel } from '../../data/modelCatalog'
import { DoubleZapIcon, KivioMark, type EffortStep } from '../AgentModelPicker'
import { BuiltinModelList, ModelRowCheck } from '../ModelSelector'
import { modelRowButtonClass, modelRowClass, useBuiltinModelCatalog } from '../builtinModelCatalog'
import { withExternalModel } from '../externalModelEffort'
import {
  formatEffortLabel,
  formatServiceTierLabel,
  isUltrafastTier,
  useExternalAgents,
  useExternalModelCatalog,
  type ExternalModelCatalog,
} from '../externalRuntimeCatalog'
import { ModelIcon } from '../../components/ModelIcon'
import {
  deriveDshPresetModes,
  derivePermissionModes,
  useDshCustomPresets,
  type ModeOption,
} from '../permissionModes'
import type { AgentRuntimeConfig, DetectedExternalAgent, ThinkingLevel } from '../types'
import { usePopoverMenu } from '../usePopoverMenu'
import { useThinkingLevel } from '../useThinkingLevel'
import type { ExternalModelServiceTier } from '../../api/externalCliSettings'
import './bots.css'

interface PopoverRect {
  left: number
  width: number
  maxHeight: number
  top?: number
  bottom?: number
  flipUp: boolean
}

function computePopoverRect(trigger: HTMLButtonElement): PopoverRect {
  const anchor = trigger.getBoundingClientRect()
  const edge = 10
  const gap = 5
  const width = Math.min(Math.max(anchor.width, 396), Math.max(280, window.innerWidth - edge * 2))
  const left = Math.max(edge, Math.min(anchor.left, window.innerWidth - width - edge))
  const cap = 368
  const spaceBelow = window.innerHeight - anchor.bottom - gap - edge
  const spaceAbove = anchor.top - gap - edge
  const flipUp = spaceBelow < 330 && spaceAbove > spaceBelow
  if (flipUp) {
    return {
      left,
      width,
      bottom: window.innerHeight - anchor.top + gap,
      maxHeight: Math.min(cap, Math.max(200, spaceAbove)),
      flipUp: true,
    }
  }
  return {
    left,
    width,
    top: anchor.bottom + gap,
    maxHeight: Math.min(cap, Math.max(200, spaceBelow)),
    flipUp: false,
  }
}

/** Clean, compact search bar aligned with the model rows inside the Bot runtime popover. */
function CompactSearchField({
  value,
  onChange,
  onSubmit,
  inputRef,
  placeholder,
}: {
  value: string
  onChange: (value: string) => void
  onSubmit: () => void
  inputRef: React.RefObject<HTMLInputElement>
  placeholder: string
}) {
  const t = useT()
  return (
    <div className="kv-bot-runtime__search">
      <Search size={13} strokeWidth={1.9} className="shrink-0 text-[var(--text-faint)]" aria-hidden="true" />
      <input
        ref={inputRef}
        value={value}
        onChange={(event) => onChange(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing || event.keyCode === 229) return
          if (event.key === 'Escape' && value) {
            event.preventDefault()
            event.stopPropagation()
            onChange('')
            return
          }
          if (event.key !== 'Enter') return
          event.preventDefault()
          onSubmit()
        }}
        placeholder={placeholder}
        aria-label={placeholder}
        className="min-w-0 flex-1 border-0 bg-transparent text-[12.5px] text-[var(--text)] outline-none placeholder:text-[var(--text-faint)]"
        data-tauri-drag-region="false"
      />
      {value && (
        <button
          type="button"
          onClick={() => {
            onChange('')
            inputRef.current?.focus({ preventScroll: true })
          }}
          aria-label={t.chatClearSearch}
          data-menu-skip=""
          className="grid size-4.5 shrink-0 place-items-center rounded-full text-[var(--text-faint)] transition-colors hover:bg-[var(--theme-surface-hover)] hover:text-[var(--text)]"
        >
          <X size={11} strokeWidth={2.2} aria-hidden="true" />
        </button>
      )}
    </div>
  )
}

/** Compact full-width effort & speed row (Orca-style segmented pills aligned with footer rows). */
function FooterEffortRow({
  steps,
  value,
  disabled,
  pending,
  serviceTiers,
  activeServiceTier,
  onSelect,
  onCycleServiceTier,
}: {
  steps: EffortStep[]
  value: string | null
  disabled: boolean
  pending: boolean
  serviceTiers: ExternalModelServiceTier[]
  activeServiceTier: ExternalModelServiceTier | null
  onSelect: (value: string) => void
  onCycleServiceTier: () => void
}) {
  const t = useT()
  const zh = useLang() === 'zh'
  const hasSpeed = serviceTiers.length > 0
  if (steps.length === 0 && !hasSpeed) {
    if (!pending) return null
    return (
      <div className="kv-bot-runtime__footer-row" aria-hidden="true">
        <span className="kv-bot-runtime__footer-label">{t.chatThinkingEffort}</span>
        <span className="text-[11px] text-[var(--text-faint)]">{t.chatRuntimeFetching}</span>
      </div>
    )
  }

  const ultrafastOn = isUltrafastTier(activeServiceTier?.id)
  const activeTierLabel = activeServiceTier
    ? formatServiceTierLabel(activeServiceTier.id, activeServiceTier.label)
    : null

  return (
    <div className="kv-bot-runtime__footer-row">
      <span className="kv-bot-runtime__footer-label">
        {steps.length > 0 ? t.chatThinkingEffort : t.chatFastMode}
      </span>
      <div className="flex min-w-0 items-center gap-1.5">
        {steps.length > 0 && (
          <div
            role="radiogroup"
            aria-label={t.chatThinkingEffort}
            className="kv-bot-runtime__effort-group"
          >
            {steps.map((step) => {
              const active = step.value === value
              return (
                <button
                  key={step.value}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  title={step.title ?? step.label}
                  disabled={disabled || step.disabled}
                  onClick={() => onSelect(step.value)}
                  className={`kv-bot-runtime__effort-pill${active ? ' is-active' : ''}`}
                >
                  {step.label}
                </button>
              )
            })}
          </div>
        )}
        {hasSpeed && (
          <button
            type="button"
            aria-pressed={activeServiceTier !== null}
            aria-label={t.chatFastMode}
            title={
              activeTierLabel
                ? (zh ? `${t.chatFastMode}：${activeTierLabel}（点击切换）` : `${t.chatFastMode}: ${activeTierLabel} (click to cycle)`)
                : (zh ? `${t.chatFastMode}（点击开启）` : `${t.chatFastMode} (click to enable)`)
            }
            onClick={onCycleServiceTier}
            className={`kv-bot-runtime__speed-btn${activeServiceTier ? ' is-active' : ''}`}
          >
            {ultrafastOn
              ? <DoubleZapIcon size={13} />
              : <Zap size={12} fill={activeServiceTier ? 'currentColor' : 'none'} aria-hidden="true" />}
            {steps.length === 0 && <span>{activeTierLabel ?? t.chatFastMode}</span>}
          </button>
        )}
      </div>
    </div>
  )
}

function FooterOptionRow({
  label,
  ariaLabel,
  options,
  value,
  onChange,
}: {
  label: string
  ariaLabel: string
  options: ModeOption[]
  value: string
  onChange: (next: string) => void
}) {
  const [open, setOpen] = useState(false)
  const wrapRef = useRef<HTMLDivElement>(null)
  const active = options.find((opt) => opt.value === value) ?? options[0]

  useEffect(() => {
    if (!open) return
    const onPointerDown = (event: PointerEvent) => {
      if (!wrapRef.current?.contains(event.target as Node)) setOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        setOpen(false)
      }
    }
    document.addEventListener('pointerdown', onPointerDown, true)
    window.addEventListener('keydown', onKeyDown, true)
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true)
      window.removeEventListener('keydown', onKeyDown, true)
    }
  }, [open])

  if (!active || options.length === 0) return null
  const ActiveIcon = active.icon

  return (
    <div ref={wrapRef} className="kv-bot-runtime__footer-row">
      <span className="kv-bot-runtime__footer-label">{label}</span>
      <div className="relative min-w-0">
        <button
          type="button"
          aria-haspopup="menu"
          aria-expanded={open}
          aria-label={ariaLabel}
          onClick={() => setOpen((prev) => !prev)}
          className="kv-bot-runtime__footer-btn"
          data-tauri-drag-region="false"
        >
          <ActiveIcon size={12.5} strokeWidth={1.9} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
          <span className="min-w-0 truncate">{active.label}</span>
          <ChevronDown
            size={12}
            className={`shrink-0 text-[var(--text-faint)] transition-transform ${open ? 'rotate-180' : ''}`}
            aria-hidden="true"
          />
        </button>
        {open && (
          <div
            role="menu"
            aria-label={ariaLabel}
            className="kv-menu kv-bot-runtime__sub-menu custom-scrollbar chat-motion-popover"
            data-tauri-drag-region="false"
          >
            {options.map((opt) => {
              const Icon = opt.icon
              const selected = opt.value === value
              return (
                <button
                  key={opt.value}
                  type="button"
                  role="menuitemradio"
                  aria-checked={selected}
                  onClick={() => {
                    onChange(opt.value)
                    setOpen(false)
                  }}
                  className={`kv-menu-row justify-between gap-2 transition-colors ${
                    selected
                      ? 'bg-[var(--theme-surface-soft)] font-medium text-[var(--text)]'
                      : 'text-[var(--text-muted)] hover:bg-[var(--theme-surface-hover)] hover:text-[var(--text)]'
                  }`}
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <Icon size={13} strokeWidth={1.8} className="shrink-0 opacity-80" aria-hidden="true" />
                    <span className="min-w-0 truncate text-left">
                      <span className="block truncate">{opt.label}</span>
                      {opt.description && (
                        <span className="block truncate text-[10.5px] font-normal text-[var(--text-faint)]">
                          {opt.description}
                        </span>
                      )}
                    </span>
                  </span>
                  {selected && <Check size={13} strokeWidth={2.2} className="shrink-0 text-[var(--accent)]" aria-hidden="true" />}
                </button>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )
}

function cleanExternalLabels(models: ExternalModelCatalog['models']): Map<string, string> {
  const stripped = models.map((item) => {
    const suffix = ` (${item.id})`
    const clean = item.label.endsWith(suffix) && item.label.length > suffix.length
      ? item.label.slice(0, -suffix.length).trim()
      : item.label
    return { id: item.id, raw: item.label, clean }
  })
  const counts = new Map<string, number>()
  for (const entry of stripped) {
    const key = entry.clean.toLowerCase()
    counts.set(key, (counts.get(key) ?? 0) + 1)
  }
  const map = new Map<string, string>()
  for (const entry of stripped) {
    map.set(entry.id, (counts.get(entry.clean.toLowerCase()) ?? 0) === 1 ? entry.clean : entry.raw)
  }
  return map
}

function CompactExternalModelList({
  catalog,
  agentName,
  selectedModelId,
  leadingRow,
  onSelected,
}: {
  catalog: ExternalModelCatalog
  agentName: string
  selectedModelId: string | null
  leadingRow: ReactNode
  onSelected: () => void
}) {
  const t = useT()
  const zh = useLang() === 'zh'
  const [query, setQuery] = useState('')
  const searchRef = useRef<HTMLInputElement>(null)
  const { models, loading, source, probeError } = catalog

  useEffect(() => {
    const id = requestAnimationFrame(() => searchRef.current?.focus({ preventScroll: true }))
    return () => cancelAnimationFrame(id)
  }, [])

  const displayLabels = useMemo(() => cleanExternalLabels(models), [models])
  const normalizedQuery = query.trim().toLowerCase()
  const visibleModels = useMemo(
    () => (normalizedQuery
      ? models.filter((item) => {
          const display = displayLabels.get(item.id) ?? item.label
          return item.id.toLowerCase().includes(normalizedQuery)
            || item.label.toLowerCase().includes(normalizedQuery)
            || display.toLowerCase().includes(normalizedQuery)
        })
      : models),
    [displayLabels, models, normalizedQuery],
  )

  const ultraCount = useMemo(
    () => models.filter((item) => (item.capabilities?.serviceTiers ?? []).some((tier) => isUltrafastTier(tier.id))).length,
    [models],
  )
  const showUltraHint = ultraCount > 0 && ultraCount < models.length

  const pick = (item: (typeof models)[number]) => {
    catalog.selectModel(item)
    onSelected()
  }

  return (
    <>
      <CompactSearchField
        value={query}
        onChange={setQuery}
        inputRef={searchRef}
        placeholder={t.chatSearchAgentModels.replace('{agent}', agentName)}
        onSubmit={() => { if (visibleModels[0]) pick(visibleModels[0]) }}
      />
      {source === 'fallback' && !loading && (
        <div className="kv-agent-picker__fallback mx-1.5">
          <span>{t.chatRuntimeProbeFailed}</span>
          <button type="button" className="kv-agent-picker__fallback-retry" onClick={() => catalog.reload(true)}>
            {t.chatRetry}
          </button>
        </div>
      )}
      {source === 'fallback' && !loading && probeError && (
        <p className="mx-2 mb-1.5 break-words text-[11px] text-[var(--text-muted)]" role="status">{probeError}</p>
      )}
      <div className="custom-scrollbar min-h-0 flex-1 overflow-y-auto px-1 pb-1">
        {!normalizedQuery && leadingRow}
        {models.length === 0 ? (
          <div className={`kv-menu-row ${loading ? 'reasoning-shimmer-text' : 'text-[var(--text-muted)]'}`}>
            {loading ? t.chatRuntimeProbingModels : t.chatRuntimeNoModels}
          </div>
        ) : visibleModels.length === 0 ? (
          <div className="px-3 py-5 text-center text-[12px] text-[var(--text-muted)]">
            {t.chatNoMatchingModels}
          </div>
        ) : (
          visibleModels.map((item, index) => {
            const selected = selectedModelId === item.id
            const label = displayLabels.get(item.id) ?? item.label
            const textOnly = item.capabilities?.inputModalities && !item.capabilities.inputModalities.includes('image')
            const ultraTier = showUltraHint
              ? (item.capabilities?.serviceTiers ?? []).find((tier) => isUltrafastTier(tier.id))
              : undefined
            return (
              <div key={item.id} className={modelRowClass(Boolean(normalizedQuery) && index === 0, selected)}>
                <button
                  type="button"
                  aria-current={selected ? 'true' : undefined}
                  title={item.id !== label ? item.id : undefined}
                  onClick={() => pick(item)}
                  className={modelRowButtonClass(selected)}
                >
                  <ModelIcon model={item.id} size={15} />
                  <span className="min-w-0 truncate">{label}</span>
                  {ultraTier && (
                    <span
                      className="kv-agent-picker__row-ultra"
                      title={ultraTier.description ?? formatServiceTierLabel(ultraTier.id, ultraTier.label)}
                    >
                      <DoubleZapIcon size={12} />
                    </span>
                  )}
                  {textOnly && (
                    <span className={`${ultraTier ? 'ml-1.5' : 'ml-auto'} shrink-0 text-[11px] font-normal text-[var(--text-faint)]`}>
                      {zh ? '仅文本' : 'Text only'}
                    </span>
                  )}
                </button>
                <ModelRowCheck selected={selected} />
              </div>
            )
          })
        )}
      </div>
    </>
  )
}

function RailAgentButton({
  label,
  title,
  icon,
  active,
  browsing,
  onSelect,
}: {
  label: string
  title?: string
  icon: ReactNode
  active: boolean
  browsing: boolean
  onSelect: () => void
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={active}
      aria-label={label}
      title={title ?? label}
      onMouseDown={(event) => event.preventDefault()}
      onClick={onSelect}
      className={`kv-bot-runtime__rail-btn${active ? ' is-active' : browsing ? ' is-browsing' : ''}`}
    >
      {icon}
    </button>
  )
}

function BotExternalTriggerInfo({
  runtime,
  agents,
  agentName,
  unavailable,
}: {
  runtime: AgentRuntimeConfig
  agents: DetectedExternalAgent[]
  agentName: string
  unavailable: boolean
}) {
  const external = useExternalModelCatalog({
    agentRuntime: runtime,
    onModelChange: () => {},
  })
  const permissions = derivePermissionModes({ target: 'titlebar', agentRuntime: runtime, agents })
  const presets = deriveDshPresetModes(runtime, useDshCustomPresets(runtime))

  const explicitModel = concreteCliModelId(runtime.externalModel)
  const explicitReasoning = runtime.externalReasoning
  const explicitSandbox = runtime.externalSandbox ?? runtime.external_sandbox
  const explicitPreset = runtime.externalAgentPreset ?? runtime.external_agent_preset

  const detailParts: string[] = []
  if (explicitModel) {
    detailParts.push(external.displayName || explicitModel)
  }
  if (explicitReasoning && explicitReasoning !== 'default') {
    detailParts.push(formatEffortLabel(explicitReasoning, explicitReasoning))
  }
  if (explicitSandbox) {
    const permLabel = permissions.options.find((opt) => opt.value === explicitSandbox)?.label
    if (permLabel) detailParts.push(permLabel)
  }
  if (explicitPreset) {
    const presetLabel = presets.options.find((opt) => opt.value === explicitPreset)?.label
    if (presetLabel) detailParts.push(presetLabel)
  }

  const serviceTierId = external.activeServiceTier?.id ?? null
  const ultrafastActive = isUltrafastTier(serviceTierId)
  const detail = detailParts.join(' · ')

  return (
    <>
      <span className="min-w-0 flex-1 truncate">
        <span className="font-medium text-[var(--text)]">
          {unavailable ? `${agentName}（当前不可用）` : agentName}
        </span>
        {detail && <span className="text-[var(--text-muted)]"> · {detail}</span>}
      </span>
      {serviceTierId && (
        ultrafastActive
          ? <DoubleZapIcon size={13.5} className="kv-agent-picker__speed-icon" />
          : <Zap size={12.5} fill="currentColor" className="kv-agent-picker__speed-icon" aria-hidden="true" />
      )}
    </>
  )
}

function BotExternalSection({
  runtime,
  agentName,
  isCurrentAgent,
  permissions,
  presets,
  onRuntimeChange,
  onClose,
}: {
  runtime: AgentRuntimeConfig
  agentName: string
  isCurrentAgent: boolean
  permissions: { options: ModeOption[]; current: string }
  presets: { options: ModeOption[]; current: string }
  onRuntimeChange: (next: AgentRuntimeConfig) => void
  onClose: () => void
}) {
  const t = useT()
  const zh = useLang() === 'zh'
  const catalog = useExternalModelCatalog({
    agentRuntime: runtime,
    onModelChange: (model, effort, tier, source) => {
      if (source !== 'catalog') {
        onRuntimeChange(withExternalModel(runtime, model, effort, tier))
      }
    },
  })

  const explicitModel = concreteCliModelId(runtime.externalModel)
  const isDefaultModelSelected = isCurrentAgent && !explicitModel
  const selectedModelId = isCurrentAgent && explicitModel ? catalog.activeModelId : null
  const effortSteps: EffortStep[] = catalog.reasoningOptions
    .filter((option) => option.id !== 'default')
    .map((option) => ({
      value: option.id,
      label: formatEffortLabel(option.id, option.label),
      disabled: false,
    }))

  const defaultHint = !explicitModel && catalog.activeModelId ? catalog.displayName : null
  const leadingRow = (
    <div className={`${modelRowClass(false, isDefaultModelSelected)} mb-1`}>
      <button
        type="button"
        aria-current={isDefaultModelSelected ? 'true' : undefined}
        onClick={() => {
          onRuntimeChange(withExternalModel(runtime, 'default', null, null))
          onClose()
        }}
        className={modelRowButtonClass(isDefaultModelSelected)}
      >
        <span className="kv-bot-runtime__dot-wrap" aria-hidden="true">
          <span className="kv-bot-runtime__dot" />
        </span>
        <span className="min-w-0 truncate">
          {zh ? '默认模型' : 'Default model'}
          {defaultHint && (
            <span className="ml-1.5 text-[11px] font-normal text-[var(--text-faint)]">
              {defaultHint}
            </span>
          )}
        </span>
      </button>
      <ModelRowCheck selected={isDefaultModelSelected} />
    </div>
  )

  const hasEffortOrSpeed = effortSteps.length > 0 || catalog.serviceTiers.length > 0 || catalog.initialLoading
  const hasFooter = hasEffortOrSpeed || permissions.options.length > 0 || presets.options.length > 0

  return {
    pane: (
      <CompactExternalModelList
        catalog={catalog}
        agentName={agentName}
        selectedModelId={selectedModelId}
        leadingRow={leadingRow}
        onSelected={onClose}
      />
    ),
    footer: hasFooter ? (
      <div className="kv-bot-runtime__footer">
        <FooterEffortRow
          steps={effortSteps}
          value={catalog.reasoningDisplayId}
          disabled={false}
          pending={catalog.initialLoading}
          serviceTiers={catalog.serviceTiers}
          activeServiceTier={isCurrentAgent ? catalog.activeServiceTier : null}
          onSelect={(nextEffort) => catalog.selectReasoning(nextEffort)}
          onCycleServiceTier={catalog.cycleServiceTier}
        />
        {permissions.options.length > 0 && (
          <FooterOptionRow
            label={t.chatPermission}
            ariaLabel={t.chatPermission}
            options={permissions.options}
            value={permissions.current}
            onChange={(nextSandbox) =>
              onRuntimeChange({
                ...runtime,
                externalSandbox: nextSandbox || null,
              })
            }
          />
        )}
        {presets.options.length > 0 && (
          <FooterOptionRow
            label={t.chatSwitchAgentPreset}
            ariaLabel={t.chatSwitchAgentPreset}
            options={presets.options}
            value={presets.current}
            onChange={(nextPreset) =>
              onRuntimeChange({
                ...runtime,
                externalAgentPreset: nextPreset || null,
              })
            }
          />
        )}
      </div>
    ) : null,
  }
}

/** Splits rail+pane body and full-width bottom footer for external CLIs cleanly. */
function BotExternalPopoverContent(props: {
  rail: ReactNode
  runtime: AgentRuntimeConfig
  agentName: string
  isCurrentAgent: boolean
  permissions: { options: ModeOption[]; current: string }
  presets: { options: ModeOption[]; current: string }
  onRuntimeChange: (next: AgentRuntimeConfig) => void
  onClose: () => void
}) {
  const { pane, footer } = BotExternalSection(props)
  return (
    <>
      <div className="kv-bot-runtime__body">
        {props.rail}
        <div className="kv-bot-runtime__pane">{pane}</div>
      </div>
      {footer}
    </>
  )
}

export function BotRuntimeFields({
  value,
  onChange,
  compact = false,
  label,
}: {
  value: BotRuntimeSelection
  onChange: (next: BotRuntimeSelection) => void
  compact?: boolean
  label?: string
}) {
  const t = useT()
  const lang = useLang()
  const zh = lang === 'zh'
  const { availableAgents, agents, status, retry } = useExternalAgents()

  const triggerRef = useRef<HTMLButtonElement>(null)
  const menuRef = useRef<HTMLDivElement>(null)
  const [rect, setRect] = useState<PopoverRect | null>(null)
  const open = rect !== null
  const close = useCallback(() => setRect(null), [])

  usePopoverMenu(open, close, menuRef)

  const externalId =
    value.agentRuntime.kind === 'external'
      ? (value.agentRuntime.externalAgentId ?? value.agentRuntime.external_agent_id ?? '')
      : ''
  const usesExternal = !value.followDefault && value.agentRuntime.kind === 'external' && Boolean(externalId)
  const usesBuiltin = !value.followDefault && !usesExternal

  const [browsedAgent, setBrowsedAgent] = useState<string>(() => (usesExternal ? externalId : 'builtin'))

  useLayoutEffect(() => {
    const trigger = triggerRef.current
    if (!open || !trigger) return
    const update = () => {
      setRect((prev) => {
        if (!prev) return prev
        const next = computePopoverRect(trigger)
        return prev.left === next.left
          && prev.top === next.top
          && prev.bottom === next.bottom
          && prev.width === next.width
          && prev.maxHeight === next.maxHeight
          ? prev
          : next
      })
    }
    const observer = new ResizeObserver(update)
    observer.observe(trigger)
    window.addEventListener('resize', update)
    return () => {
      observer.disconnect()
      window.removeEventListener('resize', update)
    }
  }, [open])

  const railAgents = useMemo(() => {
    const items = availableAgents.map((agent) => ({
      id: agent.id,
      name: agent.name,
      version: agent.version,
      available: agent.available && !agent.disabled,
    }))
    if (externalId && !items.some((a) => a.id === externalId)) {
      const known = agents.find((a) => a.id === externalId)
      items.push({
        id: externalId,
        name: known?.name ?? externalId,
        version: known?.version,
        available: false,
      })
    }
    return items
  }, [availableAgents, agents, externalId])

  const builtinCatalog = useBuiltinModelCatalog(
    usesBuiltin ? (value.providerId ?? '') : '',
    usesBuiltin ? (value.model ?? '') : '',
  )

  const handleThinkingConverge = useCallback(
    (level: ThinkingLevel) => {
      if (!usesBuiltin || !value.thinkingLevel) return
      onChange({ ...value, thinkingLevel: level })
    },
    [onChange, usesBuiltin, value],
  )

  const thinking = useThinkingLevel({
    enabled: open && browsedAgent === 'builtin',
    value: usesBuiltin ? ((value.thinkingLevel as ThinkingLevel | null) ?? null) : null,
    currentProviderId: usesBuiltin ? (value.providerId ?? '') : '',
    currentModel: usesBuiltin ? (value.model ?? '') : '',
    onChange: handleThinkingConverge,
    lang: zh ? 'zh' : 'en',
  })

  const browsedRuntime = useMemo<AgentRuntimeConfig>(() => {
    if (browsedAgent === 'builtin') return { kind: 'builtin' }
    if (usesExternal && externalId === browsedAgent) return value.agentRuntime
    return {
      kind: 'external',
      externalAgentId: browsedAgent,
      external_agent_id: browsedAgent,
    }
  }, [browsedAgent, externalId, usesExternal, value.agentRuntime])

  const browsedExternalInfo = useMemo(
    () => railAgents.find((a) => a.id === browsedAgent),
    [railAgents, browsedAgent],
  )
  const browsedPermissions = useMemo(
    () => (browsedAgent !== 'builtin'
      ? derivePermissionModes({ target: 'titlebar', agentRuntime: browsedRuntime, agents })
      : { options: [], current: '' }),
    [browsedAgent, browsedRuntime, agents],
  )
  const dshPresets = useDshCustomPresets(browsedRuntime)
  const browsedPresets = useMemo(
    () => (browsedAgent === 'dsh' && !compact
      ? deriveDshPresetModes(browsedRuntime, dshPresets)
      : { options: [], current: '' }),
    [browsedAgent, browsedRuntime, compact, dshPresets],
  )

  const currentExternalAgent = useMemo(
    () => agents.find((a) => a.id === externalId),
    [agents, externalId],
  )
  const currentExternalUnavailable = usesExternal && !availableAgents.some((a) => a.id === externalId)

  const selectChatDefault = () => {
    onChange({
      followDefault: true,
      agentRuntime: { kind: 'builtin' },
      providerId: null,
      model: null,
      thinkingLevel: null,
    })
    close()
  }

  const selectBuiltinAgent = () => {
    setBrowsedAgent('builtin')
    if (!usesBuiltin) {
      onChange({
        followDefault: false,
        agentRuntime: { kind: 'builtin' },
        providerId: value.providerId ?? null,
        model: value.model ?? null,
        thinkingLevel: value.thinkingLevel ?? null,
      })
    }
  }

  const selectExternalAgent = (agentId: string) => {
    setBrowsedAgent(agentId)
    if (!usesExternal || externalId !== agentId) {
      onChange({
        followDefault: false,
        agentRuntime: {
          kind: 'external',
          externalAgentId: agentId,
          external_agent_id: agentId,
        },
        providerId: null,
        model: null,
        thinkingLevel: null,
      })
    }
  }

  const commitExternalRuntime = (nextRuntime: AgentRuntimeConfig) => {
    const id = nextRuntime.externalAgentId ?? nextRuntime.external_agent_id ?? browsedAgent
    onChange({
      followDefault: false,
      agentRuntime: {
        ...nextRuntime,
        kind: 'external',
        externalAgentId: id,
        external_agent_id: id,
      },
      providerId: null,
      model: null,
      thinkingLevel: null,
    })
  }

  const builtinDetailParts: string[] = []
  if (usesBuiltin) {
    if (value.model) {
      builtinDetailParts.push(providerModelLabel(value.model, builtinCatalog.currentProvider))
    } else {
      builtinDetailParts.push(zh ? '默认模型' : 'Default model')
    }
    if (value.thinkingLevel) {
      builtinDetailParts.push(formatEffortLabel(value.thinkingLevel, value.thinkingLevel))
    }
  }
  const builtinDetail = builtinDetailParts.join(' · ')

  const chatDefaultLabel = zh ? '聊天默认' : 'Chat default'
  const chatDefaultHint = zh ? '沿用全局聊天设置' : 'Uses global chat setting'
  const fieldAriaLabel = label || t.chatRuntimeAgent

  const toggleOpen = () => {
    if (open) {
      close()
      return
    }
    const trigger = triggerRef.current
    if (!trigger) return
    setBrowsedAgent(usesExternal ? externalId : 'builtin')
    setRect(computePopoverRect(trigger))
  }

  const portalHost = triggerRef.current?.closest('dialog[open]') ?? document.body

  const builtinEffortSteps: EffortStep[] = thinking.hidden
    ? []
    : thinking.options.map((option) => ({
        ...option,
        title: option.value === 'off' && thinking.notice ? `${option.label} · ${thinking.notice}` : undefined,
      }))

  const builtinDefaultModelSelected = usesBuiltin && !value.model
  const builtinLeadingRow = (
    <div className={`${modelRowClass(false, builtinDefaultModelSelected)} mb-1`}>
      <button
        type="button"
        aria-current={builtinDefaultModelSelected ? 'true' : undefined}
        onClick={() => {
          onChange({
            followDefault: false,
            agentRuntime: { kind: 'builtin' },
            providerId: null,
            model: null,
            thinkingLevel: usesBuiltin ? (value.thinkingLevel ?? null) : null,
          })
          close()
        }}
        className={modelRowButtonClass(builtinDefaultModelSelected)}
      >
        <Sparkles size={13.5} strokeWidth={1.85} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
        <span className="min-w-0 truncate">{zh ? 'Kivio 默认模型' : 'Default model'}</span>
      </button>
      <ModelRowCheck selected={builtinDefaultModelSelected} />
    </div>
  )

  const popoverStyle: CSSProperties | undefined = rect
    ? {
        left: rect.left,
        width: rect.width,
        maxHeight: rect.maxHeight,
        ...(rect.top !== undefined ? { top: rect.top } : {}),
        ...(rect.bottom !== undefined ? { bottom: rect.bottom } : {}),
        ['--chat-popover-origin' as string]: rect.flipUp ? 'bottom center' : 'top center',
        ['--chat-popover-start-y' as string]: rect.flipUp ? '4px' : '-4px',
      }
    : undefined

  const railNode = (
    <div
      className="kv-bot-runtime__rail custom-scrollbar"
      role="radiogroup"
      aria-label={t.chatRuntimeAgent}
    >
      <RailAgentButton
        label="Kivio Agent"
        icon={<KivioMark size={16} variant="agent" />}
        active={usesBuiltin && browsedAgent === 'builtin'}
        browsing={value.followDefault && browsedAgent === 'builtin'}
        onSelect={selectBuiltinAgent}
      />
      {railAgents.length > 0 && (
        <span className="kv-bot-runtime__rail-sep" aria-hidden="true" />
      )}
      {railAgents.map((agent) => {
        const isSelected = usesExternal && externalId === agent.id
        const isBrowsing = value.followDefault && browsedAgent === agent.id
        const unavailable = !agent.available
        return (
          <RailAgentButton
            key={agent.id}
            label={agent.name}
            title={
              unavailable
                ? `${agent.name}（${zh ? '当前不可用' : 'Unavailable'}）`
                : agent.version
                  ? `${agent.name} · ${agent.version}`
                  : agent.name
            }
            icon={<AgentIcon id={agent.id} size={16} className={unavailable ? 'opacity-45' : undefined} />}
            active={isSelected}
            browsing={isBrowsing}
            onSelect={() => selectExternalAgent(agent.id)}
          />
        )
      })}
      {status === 'loading' && railAgents.length === 0 && (
        <span
          role="status"
          aria-label={t.chatSchedulesFindingCli}
          className="grid size-[30px] place-items-center text-[var(--text-faint)]"
        >
          <Loader2 size={14} className="animate-spin" />
        </span>
      )}
    </div>
  )

  return (
    <div className="space-y-1">
      {label && (
        <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">{label}</span>
      )}

      <div className="relative" data-tauri-drag-region="false">
        <button
          ref={triggerRef}
          type="button"
          onClick={toggleOpen}
          aria-haspopup="dialog"
          aria-expanded={open}
          aria-label={fieldAriaLabel}
          className="kv-select kv-select-button kv-bot-runtime__trigger"
          data-tauri-drag-region="false"
        >
          {value.followDefault ? (
            <>
              <span className="kv-bot-runtime__dot-wrap" aria-hidden="true">
                <span className="kv-bot-runtime__dot" />
              </span>
              <span className="min-w-0 flex-1 truncate text-[var(--text-muted)]">
                {chatDefaultLabel}
              </span>
            </>
          ) : usesExternal ? (
            <>
              <AgentIcon id={externalId} size={15} />
              <BotExternalTriggerInfo
                runtime={value.agentRuntime}
                agents={agents}
                agentName={currentExternalAgent?.name ?? externalId}
                unavailable={currentExternalUnavailable}
              />
            </>
          ) : (
            <>
              <KivioMark size={15} variant="agent" />
              <span className="min-w-0 flex-1 truncate">
                <span className="font-medium text-[var(--text)]">Kivio Agent</span>
                {builtinDetail && (
                  <span className="text-[var(--text-muted)]"> · {builtinDetail}</span>
                )}
              </span>
            </>
          )}
          <ChevronDown size={14} className="kv-select-chevron" aria-hidden="true" />
        </button>

        {open && popoverStyle && createPortal(
          <>
            <div
              className="fixed inset-0 z-[1000]"
              onClick={(event) => {
                event.stopPropagation()
                close()
              }}
              aria-hidden="true"
            />
            <div
              ref={menuRef}
              role="dialog"
              aria-label={fieldAriaLabel}
              data-own-escape=""
              data-tauri-drag-region="false"
              style={popoverStyle}
              className="kv-menu kv-bot-runtime__popover chat-motion-popover"
            >
              {/* Leading choice: Chat default */}
              <div className="kv-bot-runtime__leading">
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={value.followDefault}
                  onClick={selectChatDefault}
                  className={`kv-bot-runtime__default-row${value.followDefault ? ' is-selected' : ''}`}
                >
                  <span className="kv-bot-runtime__dot-wrap" aria-hidden="true">
                    <span className="kv-bot-runtime__dot" />
                  </span>
                  <span className="font-medium text-[var(--text)]">{chatDefaultLabel}</span>
                  <span className="min-w-0 flex-1 truncate text-[11.5px] text-[var(--text-faint)]">
                    {chatDefaultHint}
                  </span>
                  <ModelRowCheck selected={value.followDefault} />
                </button>
              </div>

              {browsedAgent === 'builtin' ? (
                <>
                  <div className="kv-bot-runtime__body">
                    {railNode}
                    <div className="kv-bot-runtime__pane">
                      <BuiltinModelList
                        key="bot-builtin"
                        catalog={builtinCatalog}
                        currentProviderId={usesBuiltin ? (value.providerId ?? '') : ''}
                        currentModel={usesBuiltin ? (value.model ?? '') : ''}
                        autoFocusSearch
                        alwaysShowSearch
                        compactSearch
                        searchPlaceholder={t.chatSearchAgentModels.replace('{agent}', 'Kivio Agent')}
                        leadingRow={builtinLeadingRow}
                        onSelect={(nextProviderId, nextModel) => {
                          onChange({
                            followDefault: false,
                            agentRuntime: { kind: 'builtin' },
                            providerId: nextProviderId,
                            model: nextModel,
                            thinkingLevel: usesBuiltin ? (value.thinkingLevel ?? null) : null,
                          })
                          close()
                        }}
                      />
                    </div>
                  </div>
                  {builtinEffortSteps.length > 0 && (
                    <div className="kv-bot-runtime__footer">
                      <FooterEffortRow
                        steps={builtinEffortSteps}
                        value={usesBuiltin ? (value.thinkingLevel ?? thinking.effective) : thinking.effective}
                        disabled={!thinking.loaded}
                        pending={false}
                        serviceTiers={[]}
                        activeServiceTier={null}
                        onSelect={(nextLevel) => {
                          onChange({
                            followDefault: false,
                            agentRuntime: { kind: 'builtin' },
                            providerId: usesBuiltin ? (value.providerId ?? null) : null,
                            model: usesBuiltin ? (value.model ?? null) : null,
                            thinkingLevel: nextLevel as ThinkingLevel,
                          })
                        }}
                        onCycleServiceTier={() => {}}
                      />
                    </div>
                  )}
                </>
              ) : (
                <BotExternalPopoverContent
                  key={browsedAgent}
                  rail={railNode}
                  runtime={browsedRuntime}
                  agentName={browsedExternalInfo?.name ?? browsedAgent}
                  isCurrentAgent={usesExternal && externalId === browsedAgent}
                  permissions={browsedPermissions}
                  presets={browsedPresets}
                  onRuntimeChange={commitExternalRuntime}
                  onClose={close}
                />
              )}
            </div>
          </>,
          portalHost,
        )}
      </div>

      {status === 'failed' && (
        <div className="flex items-center gap-2 text-[11px] text-[var(--text-muted)]">
          <span role="status">{t.externalAgentsDetectFailed}</span>
          <Button size="sm" variant="ghost" onClick={retry}>
            {t.chatRetry}
          </Button>
        </div>
      )}
    </div>
  )
}
