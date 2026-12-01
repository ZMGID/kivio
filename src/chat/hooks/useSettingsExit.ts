import { useCallback, useEffect, useRef, useState, type Dispatch, type MutableRefObject, type RefObject, type SetStateAction } from 'react'
import type { SettingsShellHandle } from '../../settings/public/shell'

type ChatView = import('../routeCodec').ChatView

interface PendingSettingsAction {
  action: () => void
  /** 目标动作会自行写路由时，不先恢复旧会话路由。 */
  restoreCurrentRoute: boolean
}

export interface UseSettingsExitOptions {
  chatView: ChatView
  setChatView: Dispatch<SetStateAction<ChatView>>
  settingsRef: RefObject<SettingsShellHandle | null>
  currentConversationIdRef: MutableRefObject<string | null>
  syncConversationRoute: (conversationId: string | null) => void
  /** 从技能 / MCP / 专家 / 知识库 / 设置回到会话时刷新技能与工具指示器。 */
  onReturnedToConversation: () => void
}

/**
 * 设置页关闭与「先保存再离开设置」的排队（无退场动画，保存通过后直接切换）。
 */
export function useSettingsExit({
  chatView,
  setChatView,
  settingsRef,
  currentConversationIdRef,
  syncConversationRoute,
  onReturnedToConversation,
}: UseSettingsExitOptions) {
  const [releaseSettings, setReleaseSettings] = useState(false)
  const pendingAfterSettingsCloseRef = useRef<PendingSettingsAction | null>(null)
  const prevChatViewRef = useRef(chatView)

  const finishExit = useCallback(() => {
    const pending = pendingAfterSettingsCloseRef.current
    pendingAfterSettingsCloseRef.current = null
    setReleaseSettings(true)
    setChatView('conversation')
    if (!pending || pending.restoreCurrentRoute) {
      syncConversationRoute(currentConversationIdRef.current)
    }
    pending?.action()
  }, [currentConversationIdRef, setChatView, syncConversationRoute])

  const closeSettings = useCallback(() => {
    if (prevChatViewRef.current !== 'settings') return
    finishExit()
  }, [finishExit])

  useEffect(() => () => {
    pendingAfterSettingsCloseRef.current = null
  }, [])

  // 中心页（技能/MCP/专家）没有自己的返回按钮，离开靠侧栏选会话/新建等任意路径。
  // 统一在「回到会话视图」这个转变点刷新技能列表与工具指示器，
  // 保证中心页里的启停/增删在回到聊天后立即生效（替代原各页 onClose 的刷新职责）。
  useEffect(() => {
    const prev = prevChatViewRef.current
    prevChatViewRef.current = chatView
    if (chatView === 'settings') {
      setReleaseSettings(false)
    } else {
      pendingAfterSettingsCloseRef.current = null
    }
    if (chatView !== 'conversation' || prev === chatView) return
    if (prev === 'skill' || prev === 'mcp' || prev === 'assistants' || prev === 'knowledge' || prev === 'settings') {
      onReturnedToConversation()
    }
  }, [chatView, onReturnedToConversation])

  const runAfterLeavingSettings = useCallback((
    action: () => void,
    options?: { restoreCurrentRoute?: boolean },
  ) => {
    if (chatView !== 'settings') {
      action()
      return
    }
    pendingAfterSettingsCloseRef.current = {
      action,
      restoreCurrentRoute: options?.restoreCurrentRoute ?? true,
    }
    // The queued navigation fires only from SettingsShell.onClose after its
    // canonical draft flush succeeds. On failure, keep settings and the action
    // in place so the user can repair/retry instead of losing the draft.
    if (settingsRef.current) settingsRef.current.requestClose()
    else finishExit()
  }, [chatView, finishExit, settingsRef])

  return { releaseSettings, closeSettings, runAfterLeavingSettings }
}
