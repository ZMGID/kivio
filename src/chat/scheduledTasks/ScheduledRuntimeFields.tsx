import type { ReactNode } from 'react'
import { Check } from 'lucide-react'
import { Button } from '../../components/Button'
import { useT } from '../../components/i18n'
import { Select, Toggle } from '../../settings/public/controls'
import { concreteCliModelId } from '../../api/cliModelId'
import type { ScheduledTaskTarget } from '../../api/scheduledTaskContracts'
import { ModelSelector } from '../ModelSelector'
import { withExternalModel } from '../externalModelEffort'
import { formatEffortLabel, formatServiceTierLabel, useExternalAgents, useExternalModelCatalog } from '../externalRuntimeCatalog'
import { deriveDshPresetModes, derivePermissionModes, useDshCustomPresets } from '../permissionModes'
import type { AgentRuntimeConfig, DetectedExternalAgent } from '../types'

type NewTarget = Extract<ScheduledTaskTarget, { kind: 'newConversation' }>

function CliFields({ runtime, agents, projectId, onChange }: {
  runtime: AgentRuntimeConfig
  agents: DetectedExternalAgent[]
  projectId?: string | null
  onChange: (runtime: AgentRuntimeConfig) => void
}) {
  const t = useT()
  const catalog = useExternalModelCatalog({
    agentRuntime: runtime,
    projectId,
    onModelChange: (model, effort, tier, source) => {
      // A schedule can keep using the CLI's default even as that default changes.
      if (source !== 'catalog') onChange(withExternalModel(runtime, model, effort, tier))
    },
  })
  const permissions = derivePermissionModes({ target: 'titlebar', agentRuntime: runtime, agents })
  const presets = deriveDshPresetModes(runtime, useDshCustomPresets(runtime))
  const cliDefault = { value: '', label: t.externalAgentsNativeProviderDefault }
  const hasReasoning = catalog.reasoningOptions.some(option => option.id !== 'default')
  const hasPermissions = permissions.options.length > 0
  const hasPresets = presets.options.length > 0

  const explicitModel = concreteCliModelId(runtime.externalModel)
  const selectedModelValue = explicitModel ? (catalog.activeModelId ?? explicitModel) : ''
  const selectedReasoningValue = runtime.externalReasoning
    ?? (explicitModel && catalog.activeModelId !== explicitModel ? (catalog.reasoningDisplayId ?? '') : '')

  return <>
    <div className={hasReasoning ? 'kv-task-grid-2' : 'kv-task-field'}>
      <div className="kv-task-field">
        <span className="kv-task-field-label">{t.chatSchedulesModel}</span>
        <Select
          value={selectedModelValue}
          ariaLabel={t.chatSchedulesModel}
          onChange={id => {
            const model = catalog.models.find(item => item.id === id)
            if (model) catalog.selectModel(model)
            else if (!id) onChange(withExternalModel(runtime, 'default', null, null))
          }}
          options={[cliDefault, ...catalog.models.map(model => ({ value: model.id, label: model.label || model.id }))]}
        />
        {catalog.initialLoading && <span role="status" className="kv-task-field-hint">{t.chatRuntimeProbingModels}</span>}
        {catalog.source === 'fallback' && !catalog.loading && (
          <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
            <span role="status" title={catalog.probeError ?? undefined}>{t.chatRuntimeProbeFailed}</span>
            <Button size="sm" variant="ghost" onClick={() => catalog.reload(true)}>{t.chatRetry}</Button>
          </div>
        )}
      </div>
      {hasReasoning && (
        <div className="kv-task-field">
          <span className="kv-task-field-label">{t.chatSchedulesThinkingLevel}</span>
          <Select
            value={selectedReasoningValue}
            ariaLabel={t.chatSchedulesThinkingLevel}
            onChange={value => catalog.selectReasoning(value || null)}
            options={[cliDefault, ...catalog.reasoningOptions.filter(option => option.id !== 'default')
              .map(option => ({ value: option.id, label: formatEffortLabel(option.id, option.label) }))]}
          />
        </div>
      )}
    </div>
    {(hasPermissions || hasPresets) && (
      <div className={hasPermissions && hasPresets ? 'kv-task-grid-2' : 'kv-task-field'}>
        {hasPermissions && (
          <div className="kv-task-field">
            <span className="kv-task-field-label">{t.chatPermission}</span>
            <Select
              value={permissions.current}
              ariaLabel={t.chatPermission}
              onChange={value => onChange({ ...runtime, externalSandbox: value || null })}
              options={permissions.options}
            />
          </div>
        )}
        {hasPresets && (
          <div className="kv-task-field">
            <span className="kv-task-field-label">{t.chatSwitchAgentPreset}</span>
            <Select
              value={presets.current}
              ariaLabel={t.chatSwitchAgentPreset}
              onChange={value => onChange({ ...runtime, externalAgentPreset: value })}
              options={presets.options}
            />
          </div>
        )}
      </div>
    )}
    {catalog.serviceTiers.length === 1 && (
      <div className="kv-task-toggle-row">
        <span>{t.chatFastMode}</span>
        <Toggle checked={catalog.fastOn} ariaLabel={t.chatFastMode} onChange={catalog.toggleFast} />
      </div>
    )}
    {catalog.serviceTiers.length > 1 && (
      <div className="kv-task-field">
        <span className="kv-task-field-label">{t.chatSpeedMode}</span>
        <Select
          value={catalog.activeServiceTier?.id ?? ''}
          ariaLabel={t.chatSpeedMode}
          onChange={value => catalog.selectServiceTier(value || null)}
          options={[
            { value: '', label: t.chatSpeedStandard },
            ...catalog.serviceTiers.map(tier => ({
              value: tier.id,
              label: formatServiceTierLabel(tier.id, tier.label),
            })),
          ]}
        />
      </div>
    )}
  </>
}

export function ScheduledRuntimeFields({ target, onChange, projectField }: {
  target: NewTarget
  onChange: (target: NewTarget) => void
  projectField?: ReactNode
}) {
  const t = useT()
  const { availableAgents, status, retry } = useExternalAgents()
  const runtime = target.agentRuntime
  const selectedAgent = runtime?.kind === 'external' ? runtime.externalAgentId ?? '' : runtime?.kind ?? ''
  const levels = [
    { value: 'off', label: t.chatSchedulesThinkingOff }, { value: 'low', label: t.chatSchedulesThinkingLow },
    { value: 'medium', label: t.chatSchedulesThinkingMedium }, { value: 'high', label: t.chatSchedulesThinkingHigh },
  ] as const

  const agentField = (
    <div className="kv-task-field">
      <span className="kv-task-field-label">{t.chatRuntimeAgent}</span>
      <Select
        value={selectedAgent}
        ariaLabel={t.chatRuntimeAgent}
        options={[
          { value: '', label: t.chatSchedulesDefaultModel },
          { value: 'builtin', label: t.chatAutomationKivioAgent },
          { value: 'chat', label: t.chatAutomationKivioChat },
          ...availableAgents.map(agent => ({ value: agent.id, label: agent.name })),
        ]}
        onChange={value => {
          if (value === selectedAgent) return
          const next: NewTarget = { kind: 'newConversation', projectId: target.projectId }
          if (value === 'builtin' || value === 'chat') next.agentRuntime = { kind: value }
          else if (value) next.agentRuntime = { kind: 'external', externalAgentId: value }
          onChange(next)
        }}
      />
      {status === 'loading' && <span role="status" className="kv-task-field-hint">{t.chatSchedulesFindingCli}</span>}
      {status === 'failed' && (
        <div className="flex items-center gap-2 text-xs text-[var(--text-muted)]">
          <span role="status">{t.externalAgentsDetectFailed}</span>
          <Button size="sm" variant="ghost" onClick={retry}>{t.chatRetry}</Button>
        </div>
      )}
      {status === 'ready' && availableAgents.length === 0 && (
        <span className="kv-task-field-hint">{t.chatSchedulesNoCli}</span>
      )}
    </div>
  )

  return <>
    {projectField ? (
      <div className="kv-task-grid-2">
        {projectField}
        {agentField}
      </div>
    ) : agentField}
    {runtime?.kind === 'external' && (
      <CliFields
        key={runtime.externalAgentId}
        runtime={runtime}
        agents={availableAgents}
        projectId={target.projectId}
        onChange={agentRuntime => onChange({ ...target, agentRuntime })}
      />
    )}
    {(runtime?.kind === 'builtin' || runtime?.kind === 'chat') && (
      <div className="kv-task-grid-2">
        <div className="kv-task-field">
          <span className="kv-task-field-label">{t.chatSchedulesModel}</span>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button
              size="sm"
              variant={target.model ? 'ghost' : 'default'}
              aria-pressed={!target.model}
              onClick={() => onChange({ ...target, providerId: null, model: null })}
            >
              {!target.model && <Check size={12} strokeWidth={2.2} className="text-[var(--accent)]" aria-hidden="true" />}
              {t.chatSchedulesDefaultModel}
            </Button>
            <ModelSelector
              portal
              currentProviderId={target.providerId ?? ''}
              currentModel={target.model ?? ''}
              onModelChange={(providerId, model) => onChange({ ...target, providerId, model })}
            />
          </div>
        </div>
        <div className="kv-task-field">
          <span className="kv-task-field-label">{t.chatSchedulesThinkingLevel}</span>
          <Select
            value={target.thinkingLevel ?? ''}
            ariaLabel={t.chatSchedulesThinkingLevel}
            onChange={value => onChange({ ...target, thinkingLevel: levels.find(level => level.value === value)?.value ?? null })}
            options={[{ value: '', label: t.chatSchedulesFollowGlobal }, ...levels]}
          />
        </div>
      </div>
    )}
  </>
}
