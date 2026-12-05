import type { AgentRuntimeConfig } from './types'

export type ExternalModelChangeSource = 'user' | 'catalog'

export type ExternalModelChange = (
  model: string,
  reasoning?: string | null,
  serviceTier?: string | null,
  source?: ExternalModelChangeSource,
) => void

const ANTIGRAVITY_EFFORT_SUFFIX = /^(.+)-(low|medium|high|xhigh|max)$/i

/** Antigravity 旧版返回的档位变体已经在模型 ID 中指定强度。 */
export function modelIncludesEffort(agentId: string | null | undefined, modelId: string | null | undefined, label?: string): boolean {
  return agentId === 'antigravity' && !!modelId && modelId !== 'default' && (
    /-(low|medium|high|xhigh|max)$/i.test(modelId) || /\((low|medium|high|xhigh|max)\)\s*$/i.test(label ?? '')
  )
}

/**
 * 旧版 Antigravity 将强度拼在模型 ID 末尾（如 `gemini-4-neon-high`）。
 * 当探测目录已经将模型与 `thought_level` 拆开，且基础模型与对应档位均在目录中时，拆出二者供
 * 展示与调档复用；旧版目录或已下线模型则原样保留。
 */
export function splitLegacyAntigravityModel(
  agentId: string | null | undefined,
  modelId: string | null | undefined,
  models: readonly { id: string }[],
  reasoningByModel: Record<string, readonly { id: string }[]>,
): { model: string; reasoning: string } | null {
  if (agentId !== 'antigravity' || !modelId || modelId === 'default') return null
  if (models.some((model) => model.id === modelId)) return null
  const match = ANTIGRAVITY_EFFORT_SUFFIX.exec(modelId.trim())
  if (!match) return null
  const baseModel = match[1]
  const suffix = match[2].toLowerCase()
  if (!models.some((model) => model.id === baseModel)) return null
  const matchedEffort = reasoningByModel[baseModel]?.find((option) => option.id.toLowerCase() === suffix)
  if (!matchedEffort) return null
  return { model: baseModel, reasoning: matchedEffort.id }
}

export function withExternalModel(runtime: AgentRuntimeConfig, model: string, reasoning?: string | null, serviceTier?: string | null): AgentRuntimeConfig {
  return {
    ...runtime,
    kind: 'external',
    externalModel: model,
    externalServiceTier: serviceTier === undefined
      ? model === runtime.externalModel ? runtime.externalServiceTier ?? null : null
      : serviceTier,
    externalReasoning: modelIncludesEffort(runtime.externalAgentId, model)
      ? null
      : reasoning === undefined ? runtime.externalReasoning ?? null : reasoning,
  }
}
