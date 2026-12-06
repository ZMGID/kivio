import { useCallback, useMemo, useState } from 'react'
import type {
  AdditionalDirectory,
  AgentRuntimeConfig,
  ModelRef,
  ThinkingLevel,
  WebSearchMode,
  WebSearchProviderOverride,
} from '../types'

export interface ComposerDraft {
  providerId: string
  model: string
  knowledgeBaseIds: string[]
  forceKnowledgeSearch: boolean
  additionalDirectories: AdditionalDirectory[]
  thinkingLevel: ThinkingLevel | null
  webSearchMode: WebSearchMode | undefined
  webSearchProviders: WebSearchProviderOverride | null
  replyModels: ModelRef[]
  agentRuntime: AgentRuntimeConfig
  /** 新对话环境：true = 首次发送时为项目新建独立 worktree（参照 T3 的 Local / New worktree）。 */
  worktree: boolean
}

type ComposerDraftInitial = Pick<
  ComposerDraft,
  'providerId' | 'model' | 'thinkingLevel' | 'agentRuntime'
>

export function useComposerDraft(initial: ComposerDraftInitial) {
  const [value, setValue] = useState<ComposerDraft>(() => ({
    ...initial,
    knowledgeBaseIds: [],
    forceKnowledgeSearch: false,
    additionalDirectories: [],
    webSearchMode: undefined,
    webSearchProviders: null,
    replyModels: [],
    worktree: false,
  }))

  const update = useCallback(<K extends keyof ComposerDraft>(key: K, next: ComposerDraft[K]) => {
    setValue((current) => ({ ...current, [key]: next }))
  }, [])

  const setProviderModel = useCallback((providerId: string, model: string) => {
    setValue((current) => ({ ...current, providerId, model }))
  }, [])

  const resetConversationContext = useCallback(() => {
    setValue((current) => ({
      ...current,
      knowledgeBaseIds: [],
      forceKnowledgeSearch: false,
      additionalDirectories: [],
      webSearchProviders: null,
      worktree: false,
    }))
  }, [])

  // 一包稳定的 setter：整体传给下游 hook 时不必逐个列依赖，身份也不随 value 变。
  const setters = useMemo(() => ({
    setProviderModel,
    resetConversationContext,
    setProviderId: (next: string) => update('providerId', next),
    setModel: (next: string) => update('model', next),
    setKnowledgeBaseIds: (next: string[]) => update('knowledgeBaseIds', next),
    setForceKnowledgeSearch: (next: boolean) => update('forceKnowledgeSearch', next),
    setAdditionalDirectories: (next: AdditionalDirectory[]) => update('additionalDirectories', next),
    setThinkingLevel: (next: ThinkingLevel | null) => update('thinkingLevel', next),
    setWebSearchMode: (next: WebSearchMode | undefined) => update('webSearchMode', next),
    setWebSearchProviders: (next: WebSearchProviderOverride | null) => update('webSearchProviders', next),
    setReplyModels: (next: ModelRef[]) => update('replyModels', next),
    setAgentRuntime: (next: AgentRuntimeConfig) => update('agentRuntime', next),
    setWorktree: (next: boolean) => update('worktree', next),
  }), [resetConversationContext, setProviderModel, update])

  return { value, setters, ...setters }
}

export type ComposerDraftSetters = ReturnType<typeof useComposerDraft>['setters']
