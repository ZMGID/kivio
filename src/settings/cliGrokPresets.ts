import { escapeTomlKey, presetTableKey, presetTomlSections, readTomlField, tomlString } from './cliPresetToml'

/**
 * Grok CLI 第三方供应商：落盘到 `~/.grok/config.toml`（与 cc-switch grokbuild 同通道）。
 *
 * 每条供应商存一份 config.toml 片段（至少含 `[models].default` + `[model."<id>"]`）；
 * 后端合并进现有文件，marketplace / ui / cli 等用户段不动。
 */

export type GrokApiBackend = 'chat_completions' | 'responses' | 'messages'

export type GrokProviderFields = {
  baseUrl: string
  apiKey: string
  model: string
  displayName: string
  apiBackend: GrokApiBackend
  /** 空串 = 不写 context_window */
  contextWindow: string
}

export const GROK_API_BACKENDS: GrokApiBackend[] = [
  'chat_completions',
  'responses',
  'messages',
]

export const DEFAULT_GROK_FIELDS: GrokProviderFields = {
  baseUrl: 'https://api.example.com/v1',
  apiKey: '',
  model: 'grok-4.7',
  displayName: '',
  apiBackend: 'responses',
  contextWindow: '500000',
}

/** 生成可落盘的 Grok config.toml 片段（只含 models / model）。 */
export function buildGrokConfigToml(fields: GrokProviderFields): string {
  const model = fields.model.trim() || 'grok-4.7'
  const key = escapeTomlKey(model)
  const lines = [
    '[models]',
    `default = ${tomlString(model)}`,
    '',
    `[model.${key}]`,
    `model = ${tomlString(model)}`,
  ]
  if (fields.baseUrl.trim()) {
    lines.push(`base_url = ${tomlString(fields.baseUrl.trim())}`)
  }
  if (fields.displayName.trim()) {
    lines.push(`name = ${tomlString(fields.displayName.trim())}`)
  }
  if (fields.apiBackend) {
    lines.push(`api_backend = ${tomlString(fields.apiBackend)}`)
  }
  const ctx = fields.contextWindow.trim()
  if (ctx && /^\d+$/.test(ctx)) {
    lines.push(`context_window = ${Number(ctx)}`)
  }
  if (fields.apiKey.trim()) {
    lines.push(`api_key = ${tomlString(fields.apiKey.trim())}`)
  }
  lines.push('')
  return lines.join('\n')
}

/**
 * 从 config.toml 抽出结构化字段。
 * 优先读 `[models].default` 指向的 `[model."…"]`；找不到就取第一个 model 表。
 */
export function parseGrokConfigToml(configToml: string): GrokProviderFields {
  if (!configToml.trim()) return { ...DEFAULT_GROK_FIELDS, baseUrl: '', model: '' }

  const { sections } = presetTomlSections(configToml)
  const defaults = sections.find(({ header }) =>
    header && !header.array && header.keys.length === 1 && header.keys[0] === 'models',
  )?.body ?? ''
  const models = sections.flatMap(({ header, body }) => {
    const id = presetTableKey(header, 'model')
    return id ? [{ id, body }] : []
  })
  const modelId = readTomlField(defaults, 'default') || models[0]?.id || ''
  const modelSection = models.find((model) => model.id === modelId)?.body ?? ''

  const backendRaw = readTomlField(modelSection, 'api_backend')
  const apiBackend: GrokApiBackend = GROK_API_BACKENDS.includes(backendRaw as GrokApiBackend)
    ? (backendRaw as GrokApiBackend)
    : 'responses'

  return {
    baseUrl: readTomlField(modelSection, 'base_url'),
    apiKey: readTomlField(modelSection, 'api_key'),
    model: readTomlField(modelSection, 'model') || modelId,
    displayName: readTomlField(modelSection, 'name'),
    apiBackend,
    contextWindow: readTomlField(modelSection, 'context_window').replace(/_/g, ''),
  }
}

/** 用结构化字段改写 config.toml 的 models/model 段；其它段原样保留（高级编辑场景）。 */
export function setGrokStructuredFields(
  currentToml: string,
  patch: Partial<GrokProviderFields>,
): string {
  const { sections, complete } = presetTomlSections(currentToml)
  if (!complete) return currentToml
  const current = parseGrokConfigToml(currentToml)
  const next: GrokProviderFields = {
    baseUrl: patch.baseUrl ?? current.baseUrl,
    apiKey: patch.apiKey ?? current.apiKey,
    model: patch.model ?? current.model,
    displayName: patch.displayName ?? current.displayName,
    apiBackend: patch.apiBackend ?? current.apiBackend,
    contextWindow: patch.contextWindow ?? current.contextWindow,
  }
  const kept = sections
    .filter(({ header }) => {
      if (!header || header.array) return true
      const [table] = header.keys
      return !(table === 'models' && header.keys.length === 1)
        && !(table === 'model' && header.keys.length > 1)
    })
    .map(({ rawHeader, body }) => rawHeader + body)
    .join('')
  const fragment = buildGrokConfigToml(next)
  if (!kept.trim()) return fragment
  const separator = /(?:\r?\n){2}$/.test(kept) ? '' : kept.endsWith('\n') ? '\n' : '\n\n'
  return kept + separator + fragment
}

export function initialGrokToml(initial?: { configToml?: string } | null): string {
  if (initial?.configToml?.trim()) return initial.configToml
  return buildGrokConfigToml(DEFAULT_GROK_FIELDS)
}

/** 轻量校验：能 parse 出 model + base_url 即过。 */
export function validateGrokConfigToml(configToml: string): string | null {
  if (!configToml.trim()) return 'empty'
  if (!presetTomlSections(configToml).complete) return 'incomplete'
  const fields = parseGrokConfigToml(configToml)
  if (!fields.model.trim()) return 'missing-model'
  if (!fields.baseUrl.trim()) return 'missing-base-url'
  return null
}
