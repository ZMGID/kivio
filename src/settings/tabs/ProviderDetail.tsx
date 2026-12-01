import { providerModelLabel } from '../../data/modelCatalog'
import { useModelDatabase } from '../../data/useModelDatabase'
import {
  Minus, Eye, Wrench, Brain,
  ArrowLeft, ChevronRight, SlidersHorizontal, List,
  Image as ImageIcon, Video, Clapperboard,
} from 'lucide-react'
import { Select, Input, SettingsGroup, FieldBlock } from '../components'
import { Button } from '../../components/Button'
import { ModelIcon } from '../../components/ModelIcon'
import { ProviderKeyList } from '../ProviderKeyList'
import { ProviderRequestPanel } from '../ProviderRequestPanel'
import { ProviderOAuthPanel } from '../ProviderOAuthPanel'
import { ProviderUsageCard } from '../ProviderUsageCard'
import { resolveModelInfo } from '../../data/modelMatching'
import { providerAuthenticationReady, isOpenCodeFree } from '../../api/tauri'
import type { I18n, Lang } from '../../components/i18n'
import type { ModelProvider, ProviderApiFormat, Settings } from '../../api/tauri'

/** 右栏正文，按配置顺序排：连接（端点/协议/密钥）→ 账户用量 → 模型 → 高级（「请求配置」二级页入口）。 */
export function ProviderDetail({
  provider,
  settings,
  onFetchModels,
  t,
  lang,
  gzipInfoOpen,
  requestPageOpen,
  onRequestPageOpenChange,
  onUpdateProvider,
  onToggleGzipInfo,
  onOpenModelPicker,
  onOpenModelDrawer,
  onRemoveEnabledModel,
}: {
  provider: ModelProvider
  settings: Settings
  onFetchModels: (id: string) => Promise<boolean>
  t: I18n
  lang: Lang
  gzipInfoOpen: Set<string>
  /** 「请求配置」二级页是否打开。由供应商页持有：打开时它要收起自己的顶栏，换供应商时要退回一级页。 */
  requestPageOpen: boolean
  onRequestPageOpenChange: (open: boolean) => void
  onUpdateProvider: (id: string, updates: Partial<ModelProvider>) => void
  onToggleGzipInfo: (id: string) => void
  onOpenModelPicker: (id: string) => void
  onOpenModelDrawer: (target: { providerId: string; model: string }) => void
  onRemoveEnabledModel: (providerId: string, model: string) => void
}) {
  useModelDatabase()
  if (requestPageOpen) {
    return (
      <>
        <button
          type="button"
          onClick={() => onRequestPageOpenChange(false)}
          className="kv-subpage-back"
          data-tauri-drag-region="false"
        >
          <ArrowLeft size={14} />
          <span>{lang === 'zh' ? '返回' : 'Back'}</span>
          <span className="kv-subpage-back-title">{t.requestConfig}</span>
        </button>
        <ProviderRequestPanel
          key={provider.id}
          provider={provider}
          t={t}
          lang={lang}
          gzipInfoOpen={gzipInfoOpen}
          onToggleGzipInfo={onToggleGzipInfo}
          onUpdateProvider={onUpdateProvider}
        />
      </>
    )
  }

  return (
    <>
    <SettingsGroup title={lang === 'zh' ? '连接' : 'Connection'}>
      <ProviderOAuthPanel key={provider.id} provider={provider} settings={settings} onFetchModels={onFetchModels} lang={lang} onUpdateProvider={onUpdateProvider} />
      <FieldBlock label={t.baseUrl}>
        <div className="kv-provider-endpoint-row">
          <Input
            className="min-w-0 flex-1"
            value={provider.baseUrl}
            disabled={Boolean(provider.request.oauth)}
            onChange={(v) => onUpdateProvider(provider.id, { baseUrl: v })}
            placeholder="https://api.openai.com/v1"
            mono
          />
          <Select
            className="w-[11.5rem] shrink-0"
            value={provider.apiFormat}
            disabled={Boolean(provider.request.oauth)}
            onChange={(apiFormat) => onUpdateProvider(provider.id, { apiFormat: apiFormat as ProviderApiFormat })}
            options={[
              { value: 'openai_chat', label: 'OpenAI Chat' },
              { value: 'openai_responses', label: 'OpenAI Responses' },
              { value: 'anthropic_messages', label: 'Anthropic' },
              { value: 'gemini', label: 'Gemini' },
              { value: 'xai_responses', label: 'Grok (xAI)' },
            ]}
          />
        </div>
      </FieldBlock>

      {isOpenCodeFree(provider) && <p className="kv-row-desc">{lang === 'zh' ? '免费模型，无需账号、API Key 或安装 OpenCode。管理模型可刷新当前免费列表。' : 'Free models: no account, API key or OpenCode installation required. Manage models to refresh the free catalog.'}</p>}
      {!provider.request.oauth && !isOpenCodeFree(provider) && (
        <ProviderKeyList key={"keys-" + provider.id} provider={provider} t={t} lang={lang} onUpdateProvider={onUpdateProvider} />
      )}

    </SettingsGroup>

    <ProviderUsageCard key={provider.id} provider={provider} lang={lang} />

    <SettingsGroup
      title={
        <>
          {lang === 'zh' ? '模型' : 'Models'}
          <span className="kv-tag tabular-nums">{provider.enabledModels.length}</span>
        </>
      }
      actions={
        <Button
          size="sm"
          disabled={!providerAuthenticationReady(provider)}
          onClick={() => onOpenModelPicker(provider.id)}
          data-tauri-drag-region="false"
        >
          <List size={12} />
          {lang === 'zh' ? '管理模型' : 'Manage models'}
        </Button>
      }
    >
        <ul className="kv-enabled-model-list">
          {provider.enabledModels.length === 0 && (
            <li className="kv-enabled-model-empty">
              {lang === 'zh' ? '还没有模型。点「管理模型」拉取并添加。' : 'No models yet. Use “Manage models” to fetch and add some.'}
            </li>
          )}
          {provider.enabledModels.map(model => {
            const caps = resolveModelInfo(model, provider.modelOverrides, provider).capabilities
            return (
              <li key={model} className="kv-enabled-model-row" onClick={() => onOpenModelDrawer({ providerId: provider.id, model })}>
                <ModelIcon model={model} size={16} />
                <span className="kv-enabled-model-name" title={model}>{providerModelLabel(model, provider)}</span>
                <span className="kv-enabled-model-badges">
                  {caps?.videoInput && (
                    <span className="kv-badge-mini kv-badge-mini--vision" title={lang === 'zh' ? '视频输入' : 'Video input'}>
                      <Video size={11} strokeWidth={2} />
                    </span>
                  )}
                  {caps?.vision && (
                    <span className="kv-badge-mini kv-badge-mini--vision" title={lang === 'zh' ? '视觉' : 'Vision'}>
                      <Eye size={11} strokeWidth={2} />
                    </span>
                  )}
                  {caps?.functionCalling && (
                    <span className="kv-badge-mini kv-badge-mini--tools" title={lang === 'zh' ? '工具调用' : 'Tools'}>
                      <Wrench size={11} strokeWidth={2} />
                    </span>
                  )}
                  {caps?.reasoning && (
                    <span className="kv-badge-mini kv-badge-mini--reasoning" title={lang === 'zh' ? '推理' : 'Reasoning'}>
                      <Brain size={11} strokeWidth={2} />
                    </span>
                  )}
                  {caps?.imageGeneration && (
                    <span className="kv-badge-mini kv-badge-mini--image" title={lang === 'zh' ? '生图' : 'Image generation'}>
                      <ImageIcon size={11} strokeWidth={2} />
                    </span>
                  )}
                  {caps?.videoGeneration && (
                    <span className="kv-badge-mini kv-badge-mini--video" title={lang === 'zh' ? '生视频' : 'Video generation'}>
                      <Clapperboard size={11} strokeWidth={2} />
                    </span>
                  )}
                </span>
                <button
                  type="button"
                  onClick={(e) => { e.stopPropagation(); onRemoveEnabledModel(provider.id, model) }}
                  className="kv-enabled-model-remove"
                  data-tauri-drag-region="false"
                  aria-label={t.removeModel}
                >
                  <Minus size={14} />
                </button>
              </li>
            )
          })}
        </ul>
    </SettingsGroup>

    <SettingsGroup title={lang === 'zh' ? '高级' : 'Advanced'}>
      <button
        type="button"
        onClick={() => onRequestPageOpenChange(true)}
        className="kv-subpage-entry kv-subpage-entry--flush"
        data-tauri-drag-region="false"
      >
        <span className="kv-subpage-entry-body">
          <span className="kv-subpage-entry-title">
            <SlidersHorizontal size={13} strokeWidth={2} aria-hidden="true" />
            {t.requestConfig}
          </span>
          <span className="kv-subpage-entry-hint">{t.requestConfigHint}</span>
        </span>
        <span className="kv-subpage-entry-trail">
          {provider.request.customHeaders.length > 0 && (
            <span className="kv-tag ok tabular-nums">
              {lang === 'zh'
                ? `${provider.request.customHeaders.length} 个头`
                : `${provider.request.customHeaders.length} headers`}
            </span>
          )}
          <span className="kv-subpage-entry-go">
            {lang === 'zh' ? '配置' : 'Edit'}
            <ChevronRight size={14} aria-hidden="true" />
          </span>
        </span>
      </button>
    </SettingsGroup>
    </>
  )
}
