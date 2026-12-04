import { Check } from 'lucide-react'
import { concreteCliModelId } from '../../api/cliModelId'
import type { BotRuntimeSelection } from '../../api/botContracts'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { Select, Toggle } from '../../settings/public/controls'
import { withExternalModel } from '../externalModelEffort'
import {
  formatEffortLabel,
  formatServiceTierLabel,
  useExternalAgents,
  useExternalModelCatalog,
} from '../externalRuntimeCatalog'
import { ModelSelector } from '../ModelSelector'
import { deriveDshPresetModes, derivePermissionModes, useDshCustomPresets } from '../permissionModes'
import type { AgentRuntimeConfig, DetectedExternalAgent } from '../types'

function BotCliRuntimeFields({
  runtime,
  agents,
  compact = false,
  onChange,
}: {
  runtime: AgentRuntimeConfig
  agents: DetectedExternalAgent[]
  compact?: boolean
  onChange: (runtime: AgentRuntimeConfig) => void
}) {
  const t = useT()
  const catalog = useExternalModelCatalog({
    agentRuntime: runtime,
    onModelChange: (model, effort, tier, source) => {
      if (source !== 'catalog') {
        onChange(withExternalModel(runtime, model, effort, tier))
      }
    },
  })
  const permissions = derivePermissionModes({ target: 'titlebar', agentRuntime: runtime, agents })
  const presets = deriveDshPresetModes(runtime, useDshCustomPresets(runtime))
  const cliDefault = { value: '', label: t.externalAgentsNativeProviderDefault }
  const hasReasoning = catalog.reasoningOptions.some((option) => option.id !== 'default')
  const hasPermissions = !compact && permissions.options.length > 0
  const hasPresets = !compact && presets.options.length > 0

  const explicitModel = concreteCliModelId(runtime.externalModel)
  const selectedModelValue = explicitModel ? (catalog.activeModelId ?? explicitModel) : ''
  const selectedReasoningValue =
    runtime.externalReasoning
    ?? (explicitModel && catalog.activeModelId !== explicitModel ? (catalog.reasoningDisplayId ?? '') : '')

  return (
    <div className="space-y-2.5 pt-1">
      <div className={hasReasoning ? 'grid grid-cols-1 gap-2 sm:grid-cols-2' : 'space-y-1'}>
        <div className="space-y-1">
          <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">{t.chatSchedulesModel}</span>
          <Select
            value={selectedModelValue}
            ariaLabel={t.chatSchedulesModel}
            onChange={(id) => {
              const model = catalog.models.find((item) => item.id === id)
              if (model) catalog.selectModel(model)
              else if (!id) onChange(withExternalModel(runtime, 'default', null, null))
            }}
            options={[
              cliDefault,
              ...catalog.models.map((model) => ({ value: model.id, label: model.label || model.id })),
            ]}
          />
          {catalog.initialLoading && (
            <span role="status" className="block text-[11px] text-[var(--text-muted)]">
              {t.chatRuntimeProbingModels}
            </span>
          )}
          {catalog.source === 'fallback' && !catalog.loading && (
            <div className="flex items-center gap-2 text-[11px] text-[var(--text-muted)]">
              <span role="status" title={catalog.probeError ?? undefined}>
                {t.chatRuntimeProbeFailed}
              </span>
              <Button size="sm" variant="ghost" onClick={() => catalog.reload(true)}>
                {t.chatRetry}
              </Button>
            </div>
          )}
        </div>

        {hasReasoning && (
          <div className="space-y-1">
            <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">
              {t.chatSchedulesThinkingLevel}
            </span>
            <Select
              value={selectedReasoningValue}
              ariaLabel={t.chatSchedulesThinkingLevel}
              onChange={(value) => catalog.selectReasoning(value || null)}
              options={[
                cliDefault,
                ...catalog.reasoningOptions
                  .filter((option) => option.id !== 'default')
                  .map((option) => ({ value: option.id, label: formatEffortLabel(option.id, option.label) })),
              ]}
            />
          </div>
        )}
      </div>

      {(hasPermissions || hasPresets) && (
        <div className={hasPermissions && hasPresets ? 'grid grid-cols-1 gap-2 sm:grid-cols-2' : 'space-y-1'}>
          {hasPermissions && (
            <div className="space-y-1">
              <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">{t.chatPermission}</span>
              <Select
                value={permissions.current}
                ariaLabel={t.chatPermission}
                onChange={(value) => onChange({ ...runtime, externalSandbox: value || null })}
                options={permissions.options}
              />
            </div>
          )}
          {hasPresets && (
            <div className="space-y-1">
              <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">
                {t.chatSwitchAgentPreset}
              </span>
              <Select
                value={presets.current}
                ariaLabel={t.chatSwitchAgentPreset}
                onChange={(value) => onChange({ ...runtime, externalAgentPreset: value })}
                options={presets.options}
              />
            </div>
          )}
        </div>
      )}

      {!compact && catalog.serviceTiers.length === 1 && (
        <div className="flex items-center justify-between gap-2 text-[12px]">
          <span className="text-[var(--text)]">{t.chatFastMode}</span>
          <Toggle checked={catalog.fastOn} ariaLabel={t.chatFastMode} onChange={catalog.toggleFast} />
        </div>
      )}

      {!compact && catalog.serviceTiers.length > 1 && (
        <div className="space-y-1">
          <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">{t.chatSpeedMode}</span>
          <Select
            value={catalog.activeServiceTier?.id ?? ''}
            ariaLabel={t.chatSpeedMode}
            onChange={(value) => catalog.selectServiceTier(value || null)}
            options={[
              { value: '', label: t.chatSpeedStandard },
              ...catalog.serviceTiers.map((tier) => ({
                value: tier.id,
                label: formatServiceTierLabel(tier.id, tier.label),
              })),
            ]}
          />
        </div>
      )}
    </div>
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
  const { availableAgents, agents, status, retry } = useExternalAgents()

  const externalId =
    value.agentRuntime.kind === 'external'
      ? (value.agentRuntime.externalAgentId ?? value.agentRuntime.external_agent_id ?? '')
      : ''

  const selectedChoice = value.followDefault
    ? 'default'
    : externalId
      ? `cli:${externalId}`
      : 'builtin'

  const thinkingOptions = [
    { value: '', label: t.chatSchedulesFollowGlobal },
    { value: 'off', label: t.chatSchedulesThinkingOff },
    { value: 'low', label: t.chatSchedulesThinkingLow },
    { value: 'medium', label: t.chatSchedulesThinkingMedium },
    { value: 'high', label: t.chatSchedulesThinkingHigh },
  ]

  const runtimeOptions = [
    { value: 'default', label: compact ? '聊天默认' : t.chatSchedulesDefaultModel },
    { value: 'builtin', label: 'Kivio Agent（内置运行时）' },
    ...availableAgents.map((agent) => ({ value: `cli:${agent.id}`, label: agent.name })),
  ]
  if (externalId && !runtimeOptions.some((opt) => opt.value === `cli:${externalId}`)) {
    const known = agents.find((a) => a.id === externalId)
    runtimeOptions.push({
      value: `cli:${externalId}`,
      label: known ? `${known.name}（当前不可用）` : externalId,
    })
  }

  const handleAgentChoiceChange = (choice: string) => {
    if (choice === selectedChoice) return
    if (choice === 'default') {
      onChange({
        followDefault: true,
        agentRuntime: { kind: 'builtin' },
        providerId: null,
        model: null,
        thinkingLevel: null,
      })
      return
    }
    if (choice === 'builtin') {
      onChange({
        followDefault: false,
        agentRuntime: { kind: 'builtin' },
        providerId: value.providerId ?? null,
        model: value.model ?? null,
        thinkingLevel: value.thinkingLevel ?? null,
      })
      return
    }
    const cliId = choice.replace(/^cli:/, '')
    onChange({
      followDefault: false,
      agentRuntime: {
        kind: 'external',
        externalAgentId: cliId,
        external_agent_id: cliId,
      },
      providerId: null,
      model: null,
      thinkingLevel: null,
    })
  }

  return (
    <div className="space-y-2">
      <div className="space-y-1">
        {label && (
          <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">{label}</span>
        )}
        <Select
          ariaLabel={label || t.chatRuntimeAgent}
          value={selectedChoice}
          onChange={handleAgentChoiceChange}
          options={runtimeOptions}
        />
        {status === 'loading' && (
          <span role="status" className="block text-[11px] text-[var(--text-muted)]">
            {t.chatSchedulesFindingCli}
          </span>
        )}
        {status === 'failed' && (
          <div className="flex items-center gap-2 text-[11px] text-[var(--text-muted)]">
            <span role="status">{t.externalAgentsDetectFailed}</span>
            <Button size="sm" variant="ghost" onClick={retry}>
              {t.chatRetry}
            </Button>
          </div>
        )}
      </div>

      {!value.followDefault && value.agentRuntime.kind === 'external' && externalId && (
        <BotCliRuntimeFields
          key={externalId}
          runtime={value.agentRuntime}
          agents={availableAgents}
          compact={compact}
          onChange={(agentRuntime) =>
            onChange({
              ...value,
              followDefault: false,
              agentRuntime: {
                ...agentRuntime,
                external_agent_id: agentRuntime.externalAgentId ?? externalId,
              },
            })
          }
        />
      )}

      {!value.followDefault && value.agentRuntime.kind !== 'external' && (
        <div className="grid grid-cols-1 gap-2 pt-1 sm:grid-cols-2">
          <div className="space-y-1">
            <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">
              {t.chatSchedulesModel}
            </span>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                size="sm"
                variant={value.model ? 'ghost' : 'default'}
                aria-pressed={!value.model}
                onClick={() => onChange({ ...value, providerId: null, model: null })}
              >
                {!value.model && (
                  <Check size={12} strokeWidth={2.2} className="text-[var(--accent)]" aria-hidden="true" />
                )}
                {t.chatSchedulesDefaultModel}
              </Button>
              <ModelSelector
                portal
                currentProviderId={value.providerId ?? ''}
                currentModel={value.model ?? ''}
                onModelChange={(providerId, model) => onChange({ ...value, providerId, model })}
              />
            </div>
          </div>

          <div className="space-y-1">
            <span className="block text-[11.5px] font-medium text-[var(--text-muted)]">
              {t.chatSchedulesThinkingLevel}
            </span>
            <Select
              value={value.thinkingLevel ?? ''}
              ariaLabel={t.chatSchedulesThinkingLevel}
              onChange={(lvl) => onChange({ ...value, thinkingLevel: lvl || null })}
              options={thinkingOptions}
            />
          </div>
        </div>
      )}
    </div>
  )
}
