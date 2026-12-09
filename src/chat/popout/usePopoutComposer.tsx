import { useRefreshContextOnSettingsChange } from '../hooks/useConversationContext'
import { conversationBotId, isPlainBlankConversation } from '../conversationFields'
import { refreshBotsSnapshot } from '../bots/botsStore'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type Dispatch, type SetStateAction } from 'react'
import {
  api,
  builtinWebSearchSupported,
  isTauriRuntime,
  type ChatMcpServer,
  type ChatToolDefinition,
} from '../../api/tauri'
import { getSettingsCached, refreshSettings, subscribeSettings, updateSettingsCached } from '../../api/settingsCache'
import { isPluginManagedServer, preservePluginManagedServers } from '../../settings/public/connectors'
import { i18n, type Lang } from '../../components/i18n'
import { notifyError, publishNotice } from '../../components/appNoticeStore'
import { hasEnabledNativeBuiltinTool, hasEnabledSkillRuntime } from '../../api/chatTools'
import { botDirectMessageRef, isBotSyntheticUserMessage } from '../../api/botContracts'
import { chatApi, type AgentRuntimeConfig } from '../api'
import { keepNewerContextMeasurement, mergeContextMeasurement, type ContextMeasurementIncoming } from '../contextPanel'
import { ContextIndicator } from '../ContextIndicator'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { isPartialConversation, mergeConversationMetadata } from '../conversationHistoryWindow'
import type { InputBarProps } from '../InputBar'
import {
  deriveDshPresetModes,
  derivePermissionModes,
  useDshCustomPresets,
} from '../permissionModes'
import { normalizeSkill, resolveSendSkillId, skillRecommendedTools, skillsForExpert } from '../skillSelection'
import { findUnavailableRecommendedTools } from '../toolAvailability'
import type {
  AdditionalDirectory,
  AgentPlanMode,
  ChatAssistant,
  ChatProject,
  ChatSet,
  Conversation,
  ConversationContextState,
  DetectedExternalAgent,
  ModelRef,
  PendingAttachment,
  SkillMeta,
  WebSearchMode,
} from '../types'

const LAST_WEB_SEARCH_MODE_KEY = 'kivio.chat.lastWebSearchMode'
const VALID_WEB_SEARCH_MODES: ReadonlySet<string> = new Set(['off', 'builtin', 'third_party'])

function loadLastWebSearchMode(): WebSearchMode | undefined {
  try {
    const raw = window.localStorage.getItem(LAST_WEB_SEARCH_MODE_KEY)
    return raw && VALID_WEB_SEARCH_MODES.has(raw) ? (raw as WebSearchMode) : undefined
  } catch {
    return undefined
  }
}

function saveLastWebSearchMode(mode: WebSearchMode): void {
  try {
    window.localStorage.setItem(LAST_WEB_SEARCH_MODE_KEY, mode)
  } catch {
    /* ignore */
  }
}

function additionalDirectoriesOf(conversation: Conversation | null | undefined): AdditionalDirectory[] {
  return conversation?.additional_directories ?? conversation?.additionalDirectories ?? []
}

const EMPTY_STRINGS: string[] = []
const EMPTY_REPLY_MODELS: ModelRef[] = []

function applyConversationMeta(
  setConversation: Dispatch<SetStateAction<Conversation | null>>,
  updated: Conversation,
) {
  setConversation((prev) => {
    if (!prev || prev.id !== updated.id) return prev
    if (updated.revision < prev.revision) return prev
    return mergeConversationMetadata(prev, updated)
  })
}

type UsePopoutComposerArgs = {
  conversation: Conversation | null
  setConversation: Dispatch<SetStateAction<Conversation | null>>
  conversationId: string
  lang: Lang
  displayMessages: Conversation['messages']
  streaming: boolean
  usesChatRuntime: boolean
  usesExternalRuntime: boolean
  runtime: AgentRuntimeConfig
  detectedExternalAgents: DetectedExternalAgent[]
  onSend: (
    content: string,
    attachments: PendingAttachment[],
    options?: Parameters<InputBarProps['onSend']>[2] & { attachmentSkillId?: string | null },
  ) => ReturnType<InputBarProps['onSend']>
  onCancel: () => void
  cancelVisible: boolean
  cancelling: boolean
  disabled: boolean
}

export function usePopoutComposer({
  conversation,
  setConversation,
  conversationId,
  lang,
  displayMessages,
  streaming,
  usesChatRuntime,
  usesExternalRuntime,
  runtime,
  detectedExternalAgents,
  onSend,
  onCancel,
  cancelVisible,
  cancelling,
  disabled,
}: UsePopoutComposerArgs): InputBarProps & { contextCompressing: boolean; projectName: string | null } {
  const conversationIdRef = useRef(conversationId)
  conversationIdRef.current = conversationId

  const loadedId = conversation?.id
  const contextState = loadedId === conversationId ? conversation?.context_state ?? conversation?.contextState ?? null : null
  // A run can publish before getConversation resolves on a newly opened window.
  const pendingContext = useRef<{ id: string; updates: ContextMeasurementIncoming[] } | null>(null)
  const loadedIdRef = useRef(loadedId)
  const [contextLoading, setContextLoading] = useState(false)
  const [contextError, setContextError] = useState('')
  const [contextCompressing, setContextCompressing] = useState(false)
  const [enabledTools, setEnabledTools] = useState<ChatToolDefinition[]>([])
  const [toolDiscoveryPending, setToolDiscoveryPending] = useState(true)
  const [enabledToolCount, setEnabledToolCount] = useState<number | null>(null)
  const [toolsDisabledReason, setToolsDisabledReason] = useState('')
  const [toolsRequested, setToolsRequested] = useState(false)
  const [mcpServers, setMcpServers] = useState<ChatMcpServer[]>([])
  const [webSearchEnabled, setWebSearchEnabled] = useState(true)
  const [providerApiFormats, setProviderApiFormats] = useState<Record<string, string>>({})
  const [providerBaseUrls, setProviderBaseUrls] = useState<Record<string, string>>({})
  const [catalog, setCatalog] = useState<{ conversationId: string; skills: SkillMeta[] } | null>(null)
  const [disabledSkillIds, setDisabledSkillIds] = useState<string[]>([])
  const [boundProject, setBoundProject] = useState<ChatProject | null>(null)
  const [boundSet, setBoundSet] = useState<ChatSet | null>(null)

  const dshCustomPresets = useDshCustomPresets(runtime)
  const composerModes = useMemo(
    () => derivePermissionModes({
      target: 'composer',
      agentRuntime: runtime,
      agents: detectedExternalAgents,
    }),
    [runtime, detectedExternalAgents],
  )
  const composerPresets = useMemo(
    () => deriveDshPresetModes(runtime, dshCustomPresets),
    [runtime, dshCustomPresets],
  )

  const projectId = conversation?.project_id ?? conversation?.projectId ?? null
  const setId = conversation?.set_id ?? conversation?.setId ?? null
  const botId = conversation?.bot_id ?? conversation?.botId ?? null
  const storedActiveSkillId = conversation?.active_skill_id ?? conversation?.activeSkillId ?? null

  const applyMeasurement = useCallback((id: string, ...updates: ContextMeasurementIncoming[]) => {
    if (loadedIdRef.current !== id) {
      const pending = pendingContext.current
      if (pending?.id === id) pending.updates.push(...updates)
      else pendingContext.current = { id, updates }
      return
    }
    setConversation(current => {
      if (current?.id !== id) return current
      const previous = current.context_state ?? current.contextState
      let next = previous
      for (const update of updates) next = mergeContextMeasurement(next, update)
      return next === previous ? current : { ...current, context_state: next, contextState: next }
    })
  }, [setConversation])

  useLayoutEffect(() => {
    loadedIdRef.current = loadedId
    const pending = pendingContext.current
    if (pending && pending.id === loadedId) {
      pendingContext.current = null
      applyMeasurement(loadedId, ...pending.updates)
    }
  }, [applyMeasurement, loadedId])

  const patchContextState = useCallback((state: ConversationContextState) => {
    applyMeasurement(conversationIdRef.current, { kind: 'snapshot', state })
  }, [applyMeasurement])

  const refreshContextStats = useCallback(async () => {
    const targetId = conversationIdRef.current
    if (!targetId) return
    setContextLoading(true)
    setContextError('')
    try {
      const result = await chatApi.getContextStats(targetId)
      if (conversationIdRef.current === targetId) {
        patchContextState(result.contextState)
      }
    } catch (err) {
      if (conversationIdRef.current === targetId) {
        setContextError(typeof err === 'string' ? err : (err as Error).message || '上下文统计失败')
      }
    } finally {
      if (conversationIdRef.current === targetId) {
        setContextLoading(false)
      }
    }
  }, [patchContextState])

  const refreshToolIndicator = useCallback(async () => {
    setToolDiscoveryPending(true)
    setToolsDisabledReason('')
    setEnabledToolCount(null)
    if (!isTauriRuntime()) {
      setToolDiscoveryPending(false)
      setEnabledTools([])
      setEnabledToolCount(null)
      setToolsDisabledReason('')
      setToolsRequested(false)
      setMcpServers([])
      return
    }
    try {
      const settings = await getSettingsCached()
      const chatTools = settings.chatTools
      setMcpServers(chatTools?.servers ?? [])
      setWebSearchEnabled(chatTools?.nativeTools?.webSearch !== false)
      setProviderApiFormats(
        Object.fromEntries((settings.providers ?? []).map((provider) => [provider.id, provider.apiFormat ?? ''])),
      )
      setProviderBaseUrls(
        Object.fromEntries((settings.providers ?? []).map((provider) => [provider.id, provider.baseUrl ?? ''])),
      )
      const nextDisabledSkillIds = chatTools?.disabledSkillIds ?? []
      setDisabledSkillIds((prev) =>
        prev.length === nextDisabledSkillIds.length
        && prev.every((id, index) => id === nextDisabledSkillIds[index])
          ? prev
          : nextDisabledSkillIds,
      )
      if (!chatTools) {
        setToolDiscoveryPending(false)
        setEnabledTools([])
        setEnabledToolCount(null)
        setToolsDisabledReason('')
        setToolsRequested(false)
        return
      }
      const anyMcpEnabled = chatTools.enabled && chatTools.servers.some((server) => server.enabled)
      const requested = anyMcpEnabled
        || hasEnabledNativeBuiltinTool(chatTools.nativeTools)
        || hasEnabledSkillRuntime(chatTools.nativeTools)
      setToolsRequested(requested)
      if (!requested) {
        setToolDiscoveryPending(false)
        setEnabledTools([])
        setEnabledToolCount(null)
        setToolsDisabledReason('')
        return
      }
      const result = await api.chatMcpListTools(true)
      const tools = result.success ? result.tools : []
      const discoveryPending = Boolean(result.discoveryPending)
      setToolDiscoveryPending(discoveryPending)
      setEnabledTools(tools)
      setEnabledToolCount(discoveryPending ? null : tools.length)
      setToolsDisabledReason(result.success ? '' : result.error || '工具不可用')
    } catch (err) {
      setToolDiscoveryPending(false)
      setEnabledTools([])
      setToolsRequested(false)
      setEnabledToolCount(null)
      setToolsDisabledReason(err instanceof Error ? err.message : String(err))
    }
  }, [])

  useEffect(() => {
    void refreshToolIndicator()
    return subscribeSettings((next) => {
      setMcpServers(next.chatTools?.servers ?? [])
      setWebSearchEnabled(next.chatTools?.nativeTools?.webSearch !== false)
    })
  }, [refreshToolIndicator])

  useTauriEvent(api.onMcpServerState, (event) => {
    if (event.state.kind !== 'connecting') void refreshToolIndicator()
  }, [refreshToolIndicator])

  useRefreshContextOnSettingsChange(loadedId === conversationId ? conversation : null, refreshContextStats)

  useEffect(() => {
    if (!projectId) {
      setBoundProject(null)
      return
    }
    let cancelled = false
    void chatApi.getProjects().then((projects) => {
      if (!cancelled) setBoundProject(projects.find((project) => project.id === projectId) ?? null)
    }).catch(() => {
      if (!cancelled) setBoundProject(null)
    })
    return () => {
      cancelled = true
    }
  }, [projectId])

  useEffect(() => {
    if (!setId) {
      setBoundSet(null)
      return
    }
    let cancelled = false
    void chatApi.getSets().then((sets) => {
      if (!cancelled) setBoundSet(sets.find((item) => item.id === setId) ?? null)
    }).catch(() => {
      if (!cancelled) setBoundSet(null)
    })
    return () => {
      cancelled = true
    }
  }, [setId])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    void api.chatSessionSkills(conversationId).then((result) => {
      if (cancelled) return
      setCatalog(result.success ? { conversationId, skills: result.skills.map(normalizeSkill) } : null)
    }).catch(() => {
      if (!cancelled) setCatalog(null)
    })
    return () => {
      cancelled = true
    }
  }, [conversationId])

  useTauriEvent(api.onChatContext, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    if (payload.live) {
      applyMeasurement(payload.conversationId, { kind: 'live', usage: payload.live })
      return
    }
    if (!payload.contextState) return
    patchContextState(payload.contextState as ConversationContextState)
    setContextError('')
  }, [applyMeasurement, patchContextState])

  useTauriEvent(api.onChatCompaction, (payload) => {
    if (payload.conversationId !== conversationIdRef.current) return
    if (payload.trigger !== 'manual') {
      setContextCompressing(payload.phase === 'started' || payload.phase === 'retrying')
    }
  }, [])

  const handleRefreshContext = useCallback(() => {
    void refreshContextStats()
  }, [refreshContextStats])

  const handleStopCompression = useCallback(() => {
    void chatApi.cancelStream(conversationId).catch((err) => setContextError(String(err)))
  }, [conversationId])

  const handleCompressContext = useCallback(async () => {
    if (contextCompressing) return
    setContextCompressing(true)
    setContextError('')
    try {
      const result = await chatApi.compressContext(conversationId)
      if (conversationIdRef.current === conversationId) {
        if (result.status === 'skipped') {
          publishNotice({ id: `context-compaction-${conversationId}`, message: result.message, tone: 'info' })
          return
        }
        setConversation(current => keepNewerContextMeasurement(result.conversation, current))
        patchContextState(result.contextState)
      }
    } catch (err) {
      if (conversationIdRef.current === conversationId) {
        setContextError(typeof err === 'string' ? err : (err as Error).message || '上下文压缩失败')
      }
    } finally {
      setContextCompressing(false)
    }
  }, [contextCompressing, conversationId, patchContextState, setConversation])

  const handleClearContext = useCallback(async () => {
    setContextError('')
    try {
      const result = await chatApi.clearContext(conversationId)
      if (conversationIdRef.current === conversationId) {
        setConversation(current => keepNewerContextMeasurement(result.conversation, current))
        patchContextState(result.contextState)
      }
    } catch (err) {
      if (conversationIdRef.current === conversationId) {
        setContextError(typeof err === 'string' ? err : (err as Error).message || '清空上下文失败')
      }
    }
  }, [conversationId, patchContextState, setConversation])

  const openMainSettings = useCallback(() => {
    void api.openSettingsWindow()
  }, [])

  const handleSelectSet = useCallback(async (set: ChatSet | null) => {
    try {
      const next = await chatApi.updateConversation(conversationId, {
        setId: set?.id ?? null,
      })
      applyConversationMeta(setConversation, next)
      setBoundSet(set)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, setConversation])

  const handleSelectAssistant = useCallback(async (assistant: ChatAssistant | null) => {
    try {
      const next = await chatApi.updateConversation(conversationId, {
        assistantId: assistant?.id ?? '',
      })
      applyConversationMeta(setConversation, next)
      if (assistant) void refreshContextStats()
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, refreshContextStats, setConversation])

  const handleChangeKnowledgeBaseIds = useCallback(async (ids: string[]) => {
    try {
      const targetBotId = conversationBotId(conversation)
      if (targetBotId) {
        await api.botsUpdate(targetBotId, { knowledgeBaseIds: ids })
        await refreshBotsSnapshot()
        if ((conversation?.knowledge_base_ids ?? conversation?.knowledgeBaseIds ?? []).length > 0) {
          const next = await chatApi.updateConversation(conversationId, { knowledgeBaseIds: [] })
          applyConversationMeta(setConversation, next)
        }
        return
      }
      const next = await chatApi.updateConversation(conversationId, { knowledgeBaseIds: ids })
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversation, conversationId, setConversation])

  const handleToggleForceKnowledgeSearch = useCallback(async () => {
    try {
      const current = conversation?.force_knowledge_search ?? conversation?.forceKnowledgeSearch ?? false
      const next = await chatApi.updateConversation(conversationId, { forceKnowledgeSearch: !current })
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversation, conversationId, setConversation])

  const handleChangeAdditionalDirectories = useCallback(async (directories: AdditionalDirectory[]) => {
    try {
      const next = await chatApi.updateConversation(conversationId, { additionalDirectories: directories })
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, setConversation])

  const handleSetWebSearchMode = useCallback(async (mode: WebSearchMode) => {
    try {
      const next = await chatApi.updateConversation(conversationId, { webSearchMode: mode })
      saveLastWebSearchMode(mode)
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, setConversation])

  const handleChangeReplyModels = useCallback(async (models: ModelRef[]) => {
    try {
      const next = await chatApi.updateConversation(conversationId, { replyModels: models })
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, setConversation])

  const handleToggleMcpServer = useCallback(async (serverId: string) => {
    try {
      const settings = await refreshSettings()
      const prevServers = settings.chatTools?.servers ?? []
      const current = prevServers.find((server) => server.id === serverId)
      if (current && isPluginManagedServer(current)) return
      const desiredEnabled = !current?.enabled
      const servers = preservePluginManagedServers(
        prevServers,
        prevServers.map((server) =>
          server.id === serverId ? { ...server, enabled: !server.enabled } : server,
        ),
      )
      setMcpServers(servers)
      await updateSettingsCached((fresh) => {
        const currentServers = fresh.chatTools?.servers ?? []
        const currentServer = currentServers.find((server) => server.id === serverId)
        if (!currentServer || isPluginManagedServer(currentServer)) return fresh
        const nextServers = preservePluginManagedServers(
          currentServers,
          currentServers.map((server) => (
            server.id === serverId ? { ...server, enabled: desiredEnabled } : server
          )),
        )
        return { ...fresh, chatTools: { ...fresh.chatTools, servers: nextServers } }
      })
      await refreshToolIndicator()
    } catch (err) {
      console.error('Failed to toggle MCP server:', err)
      notifyError(err instanceof Error ? err.message : String(err))
      void refreshToolIndicator()
    }
  }, [refreshToolIndicator])

  const handleAgentPlanModeChange = useCallback(async (mode: AgentPlanMode) => {
    try {
      const next = await chatApi.setAgentPlanMode(conversationId, mode)
      applyConversationMeta(setConversation, next)
      void refreshContextStats()
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, refreshContextStats, setConversation])

  const handleComposerModeChange = useCallback(async (value: string) => {
    if (usesExternalRuntime) {
      try {
        const next = await chatApi.setAgentRuntime(conversationId, {
          ...runtime,
          kind: 'external',
          externalSandbox: value,
        })
        applyConversationMeta(setConversation, next)
      } catch (err) {
        notifyError(err instanceof Error ? err.message : String(err))
      }
    }
  }, [conversationId, runtime, setConversation, usesExternalRuntime])

  const handleExternalPresetChange = useCallback(async (preset: string) => {
    try {
      const next = await chatApi.setAgentRuntime(conversationId, {
        ...runtime,
        kind: 'external',
        externalAgentPreset: preset,
      })
      applyConversationMeta(setConversation, next)
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }, [conversationId, runtime, setConversation])

  const assistantSnapshot = conversation?.assistant_snapshot ?? conversation?.assistantSnapshot ?? null
  const enabledSkills = useMemo(() => {
    if (loadedId !== conversationId || catalog?.conversationId !== conversationId) return []
    return skillsForExpert(catalog.skills.filter(skill => !disabledSkillIds.includes(skill.id)), assistantSnapshot)
  }, [assistantSnapshot, catalog, conversationId, disabledSkillIds, loadedId])
  const send = useCallback<InputBarProps['onSend']>((content, attachments, options) => onSend(
    content, attachments, {
      ...options,
      attachmentSkillId: resolveSendSkillId(enabledSkills, storedActiveSkillId, usesChatRuntime),
    },
  ), [enabledSkills, onSend, storedActiveSkillId, usesChatRuntime])
  const slashSkills = useMemo(
    () => enabledSkills.map((skill) => ({
      id: skill.id,
      name: skill.name,
      description: skill.description,
      argumentHint: skill.argumentHint ?? skill.argument_hint ?? undefined,
      disableModelInvocation: skill.disableModelInvocation ?? skill.disable_model_invocation,
    })),
    [enabledSkills],
  )
  const effectiveSkill = useMemo(
    () => (storedActiveSkillId
      ? enabledSkills.find((skill) => skill.id === storedActiveSkillId) ?? null
      : null),
    [enabledSkills, storedActiveSkillId],
  )
  const recommendedTools = skillRecommendedTools(effectiveSkill)
  const unavailableRecommendedTools = useMemo(
    () => findUnavailableRecommendedTools(recommendedTools, enabledTools, toolDiscoveryPending),
    [enabledTools, recommendedTools, toolDiscoveryPending],
  )
  const toolStatusHint = useMemo(() => {
    if (toolsDisabledReason && (enabledToolCount ?? 0) === 0 && (toolsRequested || recommendedTools.length > 0)) {
      return recommendedTools.length > 0
        ? `当前 Skill 需要工具，但${toolsDisabledReason}`
        : toolsDisabledReason
    }
    if (unavailableRecommendedTools.length > 0) {
      return `当前 Skill 推荐的工具不可用：${unavailableRecommendedTools.slice(0, 3).join(', ')}`
    }
    return ''
  }, [enabledToolCount, recommendedTools.length, toolsDisabledReason, toolsRequested, unavailableRecommendedTools])

  const conversationBlank = isPlainBlankConversation(conversation)
  const explicitWebSearch = conversation?.webSearchMode ?? conversation?.web_search_mode
  const webSearchMode: WebSearchMode = explicitWebSearch
    || loadLastWebSearchMode()
    || (webSearchEnabled ? 'third_party' : 'off')
  const currentAssistant = assistantSnapshot
    ? { id: assistantSnapshot.id, name: assistantSnapshot.name }
    : null
  const contextSlot = useMemo(
    () => (
      <ContextIndicator
        model={usesExternalRuntime ? runtime.externalModel : conversation?.model}
        providerId={usesExternalRuntime ? undefined : conversation?.provider_id}
        contextState={contextState}
        sessionUsage={conversation?.history_usage}
        usageMessages={conversation?.messages}
        apiFormats={providerApiFormats}
        messageCount={displayMessages.length}
        lastMessageId={displayMessages[displayMessages.length - 1]?.id}
        loading={contextLoading}
        compressing={contextCompressing}
        generating={streaming}
        error={contextError}
        usesExternalRuntime={usesExternalRuntime}
        externalAgentId={runtime.externalAgentId}
        onRefresh={handleRefreshContext}
        onCompress={handleCompressContext}
        onStopCompression={handleStopCompression}
        onClear={usesExternalRuntime ? undefined : handleClearContext}
        lang={lang}
      />
    ),
    [
      conversation?.model,
      conversation?.provider_id,
      conversation?.history_usage,
      conversation?.messages,
      runtime.externalModel,
      contextCompressing,
      contextError,
      contextLoading,
      contextState,
      displayMessages,
      handleClearContext,
      handleCompressContext,
      handleStopCompression,
      handleRefreshContext,
      providerApiFormats,
      lang,
      streaming,
      runtime.externalAgentId,
      usesExternalRuntime,
    ],
  )


  const knowledgeBaseIds = useMemo(
    () => conversation?.knowledge_base_ids ?? conversation?.knowledgeBaseIds ?? EMPTY_STRINGS,
    [conversation?.knowledge_base_ids, conversation?.knowledgeBaseIds],
  )
  const inputHistory = useMemo(
    () => conversation?.messages
      .filter((message) => message.role === 'user'
        && !isBotSyntheticUserMessage(message.content)
        && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
      .map((message) => message.content),
    [conversation?.messages],
  )
  const replyModels = useMemo(
    () => conversation?.reply_models ?? conversation?.replyModels ?? EMPTY_REPLY_MODELS,
    [conversation?.reply_models, conversation?.replyModels],
  )

  return {
    contextCompressing,
    projectName: projectId ? conversation?.folder ?? boundProject?.name ?? null : null,
    onSend: send,
    disabled: disabled || contextCompressing,
    onCancel,
    cancelVisible,
    cancelling,
    onOpenSettings: openMainSettings,
    onOpenTools: openMainSettings,
    onCompactContext: handleCompressContext,
    enabledTools,
    toolsDisabledReason,
    toolStatusHint,
    sendDisabledReason: recommendedTools.length > 0 ? toolStatusHint : '',
    agentPlanState: conversation?.agent_plan_state ?? conversation?.agentPlanState ?? null,
    agentTodoState: conversation?.agent_todo_state ?? conversation?.agentTodoState ?? null,
    onAgentPlanModeChange: handleAgentPlanModeChange,
    usesChatRuntime,
    enabledSkills: usesChatRuntime ? [] : slashSkills,
    onOpenSkillSettings: openMainSettings,
    projectId: projectId ?? undefined,
    selectedSet: boundSet,
    onSelectSet: handleSelectSet,
    currentAssistant: botId ? null : currentAssistant,
    onOpenAssistantCenter: botId ? undefined : openMainSettings,
    onSelectAssistant: botId ? undefined : handleSelectAssistant,
    autoFocus: true,
    usesExternalRuntime,
    externalAgentName: runtime.externalAgentId ?? null,
    conversationId,
    botId,
    knowledgeBaseIds,
    inputHistory,
    onLoadInputHistory: isPartialConversation(conversation) ? async () => {
      const targetId = conversationIdRef.current
      const complete = await chatApi.getConversation(targetId)
      return conversationIdRef.current === targetId
        ? complete.messages
          .filter(message => message.role === 'user'
            && !isBotSyntheticUserMessage(message.content)
            && !botDirectMessageRef(message.botDirectMessage ?? message.bot_direct_message))
          .map(message => message.content)
        : null
    } : undefined,
    onChangeKnowledgeBaseIds: handleChangeKnowledgeBaseIds,
    forceKnowledgeSearch: conversation?.force_knowledge_search ?? conversation?.forceKnowledgeSearch ?? false,
    onToggleForceKnowledgeSearch: handleToggleForceKnowledgeSearch,
    additionalDirectories: additionalDirectoriesOf(conversation),
    onChangeAdditionalDirectories: handleChangeAdditionalDirectories,
    additionalDirectoryPrimaryRoot: boundProject?.root_path ?? boundProject?.rootPath ?? null,
    mcpServers,
    onToggleMcpServer: handleToggleMcpServer,
    webSearchMode,
    onSetWebSearchMode: handleSetWebSearchMode,
    builtinWebSearchSupported: builtinWebSearchSupported(
      providerApiFormats[conversation?.provider_id ?? ''],
      providerBaseUrls[conversation?.provider_id ?? ''],
    ),
    replyModels,
    onChangeReplyModels: handleChangeReplyModels,
    contextSlot,
    modeOptions: composerModes.options,
    modeValue: composerModes.current,
    onModeChange: handleComposerModeChange,
    presetOptions: composerPresets.options,
    presetValue: composerPresets.current,
    onPresetChange: handleExternalPresetChange,
    presetLocked: Boolean(conversation) && !conversationBlank,
    presetLockedReason: i18n[lang].chatAgentPresetLocked,
  }
}
