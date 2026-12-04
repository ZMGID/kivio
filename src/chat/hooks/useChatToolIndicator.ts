import { useCallback, useEffect, useRef, useState } from 'react'
import {
  api, builtinWebSearchSupported, resolveProviderWebSearchMode, type ChatMcpServer, type ChatToolDefinition, type Settings,
} from '../../api/tauri'
import { notifyError } from '../../components/appNoticeStore'
import { getSettingsCached, peekSettings, subscribeSettings, updateSettingsCached } from '../../api/settingsCache'
import { isPluginManagedServer, preservePluginManagedServers } from '../../settings/public/connectors'
import { isTauriRuntime } from '../utils'
import { scheduleIdleTask } from '../idleTask'
import { readChatToolAvailability } from '../toolAvailability'
import { useTauriEvent } from './useTauriEvent'
import { DEFAULT_APPROVAL_POLICY } from '../approvalPolicies'
import type { WebSearchMode } from '../types'

export interface UseChatToolIndicatorOptions {
  /** 审批策略 / MCP 开关落盘后通知宿主（App 级 settings 变更回调）。 */
  onSettingsChange?: () => void
  initialRead?: 'idle' | 'immediate'
}

/**
 * 输入栏工具指示器与顶栏权限胶囊的数据 owner：从 settings 读一份「工具能力快照」
 * （启用的 MCP server、原生工具开关、审批策略、禁用 Skill）以及供应商能力表
 * （apiFormat / baseUrl / OAuth 类型，用于判断内置联网搜索能不能选），再经
 * `chat_mcp_list_tools(cached_only)` 被动读工具目录 —— 不连接服务器、不延长空闲寿命。
 *
 * 写入路径（审批策略、MCP 开关）一律读-改-写：后端 OAuth 刷新会改写 servers[].auth，
 * 拿缓存快照整体保存会把新 token 覆盖回旧值。
 */
export function useChatToolIndicator({ onSettingsChange, initialRead = 'idle' }: UseChatToolIndicatorOptions) {
  const [enabledTools, setEnabledTools] = useState<ChatToolDefinition[]>([])
  const [mcpServers, setMcpServers] = useState<ChatMcpServer[]>([])
  const [webSearchEnabled, setWebSearchEnabled] = useState(true)
  const [providerApiFormats, setProviderApiFormats] = useState<Record<string, string>>({})
  const [providerOAuthTypes, setProviderOAuthTypes] = useState<Record<string, string>>({})
  const [providerBaseUrls, setProviderBaseUrls] = useState<Record<string, string>>({})
  const [enabledToolCount, setEnabledToolCount] = useState<number | null>(null)
  const [toolDiscoveryPending, setToolDiscoveryPending] = useState(true)
  const [toolsDisabledReason, setToolsDisabledReason] = useState('')
  const [toolsRequested, setToolsRequested] = useState(false)
  const [approvalPolicy, setApprovalPolicyState] = useState(DEFAULT_APPROVAL_POLICY)
  const [disabledSkillIds, setDisabledSkillIds] = useState<string[]>([])
  const latestRefresh = useRef(0)

  const applySettings = useCallback(({ chatTools, providers = [] }: Settings) => {
    setMcpServers(chatTools?.servers ?? [])
    setWebSearchEnabled(chatTools?.nativeTools?.webSearch !== false)
    setProviderOAuthTypes(Object.fromEntries(providers.map((provider) => [provider.id, provider.request?.oauth?.provider ?? ''])))
    setProviderApiFormats(Object.fromEntries(providers.map((provider) => [provider.id, provider.apiFormat ?? ''])))
    setProviderBaseUrls(Object.fromEntries(providers.map((provider) => [provider.id, provider.baseUrl ?? ''])))
    const nextDisabledSkillIds = chatTools?.disabledSkillIds ?? []
    setDisabledSkillIds((prev) =>
      prev.length === nextDisabledSkillIds.length
      && prev.every((id, index) => id === nextDisabledSkillIds[index])
        ? prev
        : nextDisabledSkillIds,
    )
  }, [])

  const resetToolCatalog = useCallback((reason = '') => {
    setToolDiscoveryPending(false)
    setEnabledTools([])
    setEnabledToolCount(null)
    setToolsDisabledReason(reason)
    setToolsRequested(false)
  }, [])

  const refresh = useCallback(async () => {
    const request = ++latestRefresh.current
    setToolDiscoveryPending(true)
    setEnabledToolCount(null)
    setToolsDisabledReason('')
    if (!isTauriRuntime()) {
      resetToolCatalog()
      setApprovalPolicyState(DEFAULT_APPROVAL_POLICY)
      setMcpServers([])
      return
    }
    try {
      const readSettings = await getSettingsCached()
      if (request !== latestRefresh.current) return
      const settings = peekSettings() ?? readSettings
      applySettings(settings)
      const chatTools = settings.chatTools
      setApprovalPolicyState(chatTools?.approvalPolicy || DEFAULT_APPROVAL_POLICY)
      if (!chatTools) {
        resetToolCatalog()
        return
      }
      const availability = await readChatToolAvailability(chatTools)
      if (request !== latestRefresh.current) return
      setToolsRequested(availability.toolsRequested)
      setEnabledTools(availability.enabledTools)
      setToolDiscoveryPending(availability.toolDiscoveryPending)
      setEnabledToolCount(availability.enabledToolCount)
      setToolsDisabledReason(availability.toolsDisabledReason)
    } catch (err) {
      if (request !== latestRefresh.current) return
      resetToolCatalog(err instanceof Error ? err.message : String(err))
      setApprovalPolicyState(DEFAULT_APPROVAL_POLICY)
    }
  }, [applySettings, resetToolCatalog])

  const setApprovalPolicy = useCallback(async (nextApprovalPolicy: string) => {
    setApprovalPolicyState(nextApprovalPolicy)
    try {
      await updateSettingsCached((settings) => ({
        ...settings,
        chatTools: {
          ...settings.chatTools,
          approvalPolicy: nextApprovalPolicy,
        },
      }))
      onSettingsChange?.()
    } catch (err) {
      console.error('Failed to update approval policy:', err)
      notifyError(err instanceof Error ? err.message : String(err))
      void refresh()
    }
  }, [onSettingsChange, refresh])

  const toggleMcpServer = useCallback(async (serverId: string) => {
    try {
      const current = mcpServers.find((server) => server.id === serverId)
      // 插件托管的 server 只走「扩展 → 插件」开关。
      if (!current || isPluginManagedServer(current)) return
      const desiredEnabled = !current.enabled
      const servers = preservePluginManagedServers(
        mcpServers,
        mcpServers.map((server) =>
          server.id === serverId ? { ...server, enabled: desiredEnabled } : server,
        ),
      )
      // 乐观更新本地列表（开关即时反馈），保存后由 refresh 校正。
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
      onSettingsChange?.()
      await refresh()
    } catch (err) {
      console.error('Failed to toggle MCP server:', err)
      notifyError(err instanceof Error ? err.message : String(err))
      void refresh()
    }
  }, [mcpServers, onSettingsChange, refresh])

  useTauriEvent(api.onMcpServerState, (event) => {
    if (event.state.kind !== 'connecting') void refresh()
  }, [refresh])

  useEffect(() => {
    if (initialRead === 'idle') return scheduleIdleTask(() => { void refresh() }, 1500)
    void refresh()
  }, [initialRead, refresh])

  // Settings changes update the controls as soon as the snapshot arrives.
  // The catalog still waits for server events and uses only cached discovery.
  useEffect(() => subscribeSettings(applySettings), [applySettings])

  function webSearchForProvider(providerId: string | null | undefined, preferredMode: WebSearchMode) {
    const id = providerId ?? ''
    const oauthProvider = providerOAuthTypes[id]
    return {
      mode: resolveProviderWebSearchMode(preferredMode, oauthProvider),
      builtinSupported: builtinWebSearchSupported(providerApiFormats[id], providerBaseUrls[id], oauthProvider),
    }
  }

  return {
    enabledTools,
    mcpServers,
    webSearchEnabled,
    providerApiFormats,
    providerOAuthTypes,
    webSearchForProvider,
    enabledToolCount,
    toolDiscoveryPending,
    toolsDisabledReason,
    toolsRequested,
    approvalPolicy,
    disabledSkillIds,
    refresh,
    setApprovalPolicy,
    toggleMcpServer,
  }
}
