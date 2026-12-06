import { updateSettingsCached } from '../../api/settingsCache'
import { useCallback, useRef, type MutableRefObject } from 'react'
import { persistLastChatModelToSettings, saveLastThinkingLevel, saveLastWebSearchMode } from '../composerPreferences'
import { saveLastModel, type ChatModelBinding } from '../../data/chatModelPreference'
import { api } from '../../api/tauri'
import { chatApi } from '../api'
import { findBotById, getBotsSnapshotSync, refreshBotsSnapshot } from '../bots/botsStore'
import { conversationBotId } from '../conversationFields'
import { useAgentSelection } from './useAgentSelection'
import { withExternalModel, type ExternalModelChangeSource } from '../externalModelEffort'
import { saveLastAgentRuntime } from '../lastAgentRuntime'
import type {
  AdditionalDirectory,
  AgentRuntimeConfig,
  Conversation,
  ModelRef,
  ThinkingLevel,
  WebSearchMode,
  WebSearchProviderOverride,
} from '../types'
import type { ComposerDraftSetters } from './useComposerDraft'

export interface UseConversationMetaMutationsOptions {
  /** 读最新会话用 ref 而不是 state：handler 身份不随会话对象换引用而变。 */
  currentConversationRef: MutableRefObject<Conversation | null>
  /** 当前生效的运行时（有会话取会话的，否则取草稿）；外部 CLI 的模型 / 沙盒 / 预设都在它上面改。 */
  activeAgentRuntime: AgentRuntimeConfig
  /** 没有会话时只改草稿；草稿在首次发送创建会话时落地。传 `useComposerDraft().setters`（稳定）。 */
  draft: Pick<
    ComposerDraftSetters,
    | 'setProviderModel' | 'setThinkingLevel' | 'setWebSearchMode' | 'setReplyModels'
    | 'setKnowledgeBaseIds' | 'setForceKnowledgeSearch' | 'setAdditionalDirectories' | 'setAgentRuntime'
  >
  draftForceKnowledgeSearch: boolean
  /** 纯元数据更新：合并后端元数据但保留 messages 引用（不击穿气泡 memo）。 */
  applyConversationMeta: (updated: Conversation) => void
  /** 会改 goal / 运行时这类可能带消息的更新：只在仍是当前会话时采纳。 */
  applyConversationIfCurrent: (expectedId: string, conversation: Conversation) => boolean
  setStreamErrorForConversation: (conversationId: string, message: string) => void
}

function errorMessage(err: unknown, fallback: string): string {
  return typeof err === 'string' ? err : (err as Error).message || fallback
}

/** 会话元数据（模型 / 思考等级 / 联网 / 多答 / 知识库 / 附加目录 / 运行时 / Goal）的写入口。 */
export function useConversationMetaMutations({
  currentConversationRef,
  activeAgentRuntime,
  draft,
  draftForceKnowledgeSearch,
  applyConversationMeta,
  applyConversationIfCurrent,
  setStreamErrorForConversation,
}: UseConversationMetaMutationsOptions) {
  const { pending: savingSelection, save } = useAgentSelection(currentConversationRef.current?.id ?? null)
  /**
   * 「先改草稿，有会话再落库」的公共骨架。`onError` 为空时静默（知识库这类不值得打断的更新）。
   */
  const updateMeta = useCallback(async (
    updates: Parameters<typeof chatApi.updateConversation>[1],
    logLabel: string,
    errorFallback?: string,
  ) => {
    const conversation = currentConversationRef.current
    if (!conversation) return
    const conversationId = conversation.id
    try {
      const updated = await chatApi.updateConversation(conversationId, updates)
      applyConversationMeta(updated)
    } catch (err) {
      console.error(`Failed to ${logLabel}:`, err)
      if (errorFallback) setStreamErrorForConversation(conversationId, errorMessage(err, errorFallback))
    }
  }, [applyConversationMeta, currentConversationRef, setStreamErrorForConversation])

  const latestPick = useRef(0)
  const changeSelection = useCallback(async (
    runtime: AgentRuntimeConfig,
    binding?: ChatModelBinding,
    source: ExternalModelChangeSource = 'user',
  ) => {
    const pick = source === 'user' ? ++latestPick.current : null
    const currentConv = currentConversationRef.current
    const id = currentConv?.id
    const botId = conversationBotId(currentConv)
    const apply = async () => {
      let updatedConv: Conversation | null = null
      if (id) {
        updatedConv = binding
          ? await chatApi.updateConversation(id, binding)
          : await chatApi.setAgentRuntime(id, runtime)
        applyConversationMeta(updatedConv)
      }
      // A catalog result belongs only to the conversation (or welcome draft) it resolved.
      if (pick === null) {
        if (!id) draft.setAgentRuntime(runtime)
        return
      }
      if (pick !== latestPick.current) return
      if (botId) {
        // Switching runtime/model inside a Bot's Home Chat syncs the Bot's saved brain without
        // mutating the user's global non-Bot chat default model.
        const bot = findBotById(getBotsSnapshotSync().bots, botId)
        if (bot && bot.homeConversationId === id && updatedConv) {
          void api
            .botsUpdate(botId, {
              runtime: {
                followDefault: false,
                agentRuntime: updatedConv.agent_runtime ?? runtime,
                providerId: updatedConv.provider_id ?? binding?.providerId ?? null,
                model: updatedConv.model ?? binding?.model ?? null,
                thinkingLevel: updatedConv.thinking_level ?? null,
              },
            })
            .then(() => refreshBotsSnapshot())
            .catch(() => {})
        }
        return
      }
      draft.setAgentRuntime(runtime)
      saveLastAgentRuntime(runtime)
      if (binding) {
        draft.setProviderModel(binding.providerId, binding.model)
        saveLastModel(binding.providerId, binding.model)
        void persistLastChatModelToSettings(binding.providerId, binding.model)
      }
    }
    if (!id) return apply()
    try {
      await save(id, apply)
    } catch (err) {
      setStreamErrorForConversation(id, errorMessage(err, binding ? '模型切换失败' : 'Agent 切换失败'))
    }
  }, [applyConversationMeta, currentConversationRef, draft, save, setStreamErrorForConversation])

  const changeModel = useCallback((providerId: string, model: string) =>
    changeSelection(activeAgentRuntime, { providerId, model }), [activeAgentRuntime, changeSelection])

  const changeThinkingLevel = useCallback(async (level: ThinkingLevel | null) => {
    const currentConv = currentConversationRef.current
    const botId = conversationBotId(currentConv)
    if (!botId) {
      draft.setThinkingLevel(level)
      saveLastThinkingLevel(level) // 记住为全局默认，不再回落到 high
    }
    await updateMeta({ thinkingLevel: level }, 'change thinking level', '思考等级切换失败')
    if (botId && currentConv) {
      const bot = findBotById(getBotsSnapshotSync().bots, botId)
      if (bot && bot.homeConversationId === currentConv.id && !bot.runtime.followDefault) {
        void api
          .botsUpdate(botId, {
            runtime: {
              ...bot.runtime,
              thinkingLevel: level,
            },
          })
          .then(() => refreshBotsSnapshot())
          .catch(() => {})
      }
    }
  }, [currentConversationRef, draft, updateMeta])

  // 会话级三态联网搜索：持久化到会话（欢迎页先存草稿），并记住为全局默认——之后所有
  // 新会话 / 未显式设置的会话自动沿用（与思考等级同款）。
  const setWebSearchMode = useCallback(async (mode: WebSearchMode) => {
    draft.setWebSearchMode(mode)
    saveLastWebSearchMode(mode)
    await updateMeta({ webSearchMode: mode }, 'change web search mode', '联网搜索模式切换失败')
  }, [draft, updateMeta])

  // 搜索源覆盖（本对话）：不走草稿——欢迎页还没有会话，选择没有落点，只在有会话时写库。
  // 传空对象＝清除覆盖，回退设置默认。
  const setWebSearchProviders = useCallback(async (next: WebSearchProviderOverride) => {
    // 欢迎页 / 还没落库的新对话没有会话可以挂覆盖：直接改全局默认。
    // （否则选择器只能禁用，表现就是「锁死了、换不了」。）
    if (!currentConversationRef.current) {
      await updateSettingsCached(current => ({
        ...current,
        lens: {
          ...current.lens,
          webSearch: {
            ...current.lens.webSearch,
            ...(next.provider ? { provider: next.provider } : {}),
            // undefined = 跟随搜索源 → 全局默认要显式清掉独立的 fetch 源
            fetchProvider: next.fetchProvider ?? null,
          } as typeof current.lens.webSearch,
        },
      })).catch(() => {})
      return
    }
    await updateMeta({ webSearchProviders: next }, 'change search provider', '搜索供应商切换失败')
  }, [currentConversationRef, updateMeta])

  // 多模型一问多答：上限 4 由 UI 侧约束。
  const changeReplyModels = useCallback(async (models: ModelRef[]) => {
    draft.setReplyModels(models)
    await updateMeta({ replyModels: models }, 'update reply models', '多答模型更新失败')
  }, [draft, updateMeta])

  const changeKnowledgeBaseIds = useCallback(async (ids: string[]) => {
    draft.setKnowledgeBaseIds(ids)
    await updateMeta({ knowledgeBaseIds: ids }, 'update knowledge bases')
  }, [draft, updateMeta])

  const changeAdditionalDirectories = useCallback(async (directories: AdditionalDirectory[]) => {
    draft.setAdditionalDirectories(directories)
    await updateMeta({ additionalDirectories: directories }, 'update additional directories', '附加目录更新失败')
  }, [draft, updateMeta])

  const toggleForceKnowledgeSearch = useCallback(async () => {
    const conversation = currentConversationRef.current
    const next = !(conversation
      ? (conversation.force_knowledge_search ?? conversation.forceKnowledgeSearch ?? false)
      : draftForceKnowledgeSearch)
    draft.setForceKnowledgeSearch(next)
    await updateMeta({ forceKnowledgeSearch: next }, 'update force knowledge search')
  }, [currentConversationRef, draft, draftForceKnowledgeSearch, updateMeta])

  const changeRuntime = useCallback((runtime: AgentRuntimeConfig) => changeSelection(runtime), [changeSelection])

  const changeExternalModel = useCallback((
    model: string, reasoning?: string | null, serviceTier?: string | null, source?: ExternalModelChangeSource,
  ) => changeSelection(withExternalModel(activeAgentRuntime, model, reasoning, serviceTier), undefined, source),
  [activeAgentRuntime, changeSelection])

  const changeExternalSandbox = useCallback(async (sandbox: string) => {
    await changeRuntime({ ...activeAgentRuntime, kind: 'external', externalSandbox: sandbox })
  }, [activeAgentRuntime, changeRuntime])

  const changeExternalPreset = useCallback(async (preset: string) => {
    await changeRuntime({ ...activeAgentRuntime, kind: 'external', externalAgentPreset: preset })
  }, [activeAgentRuntime, changeRuntime])

  /** 审批卡里「本次及以后」选择的沙盒档位：写会话，只有仍是当前会话时才同步草稿 / 全局默认。 */
  const persistApprovedExternalSandbox = useCallback(async (
    conversationId: string,
    runtime: AgentRuntimeConfig,
    sandbox: string,
  ) => {
    const next: AgentRuntimeConfig = { ...runtime, kind: 'external', externalSandbox: sandbox }
    try {
      const updated = await chatApi.setAgentRuntime(conversationId, next)
      if (applyConversationIfCurrent(conversationId, updated)) {
        draft.setAgentRuntime(next)
        saveLastAgentRuntime(next)
      }
    } catch (error) {
      console.error('Failed to persist the post-approval permission mode:', error)
      setStreamErrorForConversation(conversationId, errorMessage(error, '权限模式保存失败'))
    }
  }, [applyConversationIfCurrent, draft, setStreamErrorForConversation])

  const runGoalMutation = useCallback(async (
    mutation: (conversationId: string) => Promise<Conversation>,
    continueWhenActive = false,
  ) => {
    const conversationId = currentConversationRef.current?.id
    if (!conversationId) return
    try {
      const updated = await mutation(conversationId)
      applyConversationIfCurrent(conversationId, updated)
      const goal = updated.goal_state ?? updated.goalState
      if (continueWhenActive && goal && (goal.status === 'active' || goal.status === 'verifying')) {
        void chatApi.continueGoal(conversationId).then((result) => {
          applyConversationIfCurrent(conversationId, result)
        }).catch((error) => {
          setStreamErrorForConversation(conversationId, error instanceof Error ? error.message : String(error))
        })
      }
    } catch (error) {
      setStreamErrorForConversation(conversationId, errorMessage(error, 'Goal 操作失败'))
      throw error
    }
  }, [applyConversationIfCurrent, currentConversationRef, setStreamErrorForConversation])

  const editGoal = useCallback((objective: string) => runGoalMutation(
    (conversationId) => chatApi.editGoal(conversationId, objective),
    true,
  ), [runGoalMutation])
  const pauseGoal = useCallback(() => runGoalMutation(chatApi.pauseGoal), [runGoalMutation])
  const resumeGoal = useCallback(() => runGoalMutation(chatApi.resumeGoal, true), [runGoalMutation])
  const cancelGoal = useCallback(() => runGoalMutation(chatApi.cancelGoal), [runGoalMutation])

  return {
    savingSelection,
    changeModel,
    changeThinkingLevel,
    setWebSearchMode,
    setWebSearchProviders,
    changeReplyModels,
    changeKnowledgeBaseIds,
    changeAdditionalDirectories,
    toggleForceKnowledgeSearch,
    changeRuntime,
    changeExternalModel,
    changeExternalSandbox,
    changeExternalPreset,
    persistApprovedExternalSandbox,
    editGoal,
    pauseGoal,
    resumeGoal,
    cancelGoal,
  }
}
