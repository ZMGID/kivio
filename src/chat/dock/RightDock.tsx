// Right Dock 容器：tab 条（文件树 / Git / PR / 终端 / 任务）+ 常驻面板 + 左缘拖拽调宽 + 折叠滑出。
// 宽度通过 CSS 变量 --chat-dock-width 直写（拖拽过程不触发 React 重渲），松手才持久化。
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react'
import { createPortal } from 'react-dom'
import { Activity, Brain, Files, FolderTree, GitBranch, GitPullRequest, House, LayoutDashboard, ListTodo, MessageCircleQuestion, MessageSquare, Monitor, Plus, Settings2, Smartphone, Terminal, X } from 'lucide-react'
import { i18n, type Lang } from '../../components/i18n'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { scheduleIdleTask } from '../idleTask'
import { FileTreePanel } from './FileTreePanel'
import { GitPanel } from './GitPanel'
import { PullRequestsPanel } from './PullRequestsPanel'
import { BackgroundTasksPanel } from './BackgroundTasksPanel'
import { DevicePanel } from './DevicePanel'
import { PreviewPanel } from './PreviewPanel'
import { SideAskPanel, type DockSideAskRequest } from './SideAskPanel'
import { BotItemsPanel } from '../bots/BotItemsPanel'
import { BotPagesPanel } from '../bots/BotPagesPanel'
import { BotSoulMemoryPanel } from '../bots/BotSoulMemoryPanel'
import { BotChatsPanel } from '../bots/BotChatsPanel'
import { BotSettingsPanel } from '../bots/BotSettingsPanel'
import { findBotById, useBotsSnapshot } from '../bots/botsStore'
import { SidebarToggleIcon } from '../SidebarToggleIcon'
import { SubagentSidebar } from '../AgentHub'
import type { ChatMessage } from '../types'
import type { DockSubagent } from './dockPreview'

export type DockTab =
  | 'bot_items'
  | 'bot_pages'
  | 'bot_memory'
  | 'bot_chats'
  | 'bot_settings'
  | 'side_ask'
  | 'files'
  | 'git'
  | 'pulls'
  | 'terminal'
  | 'tasks'
  | 'devices'
  | 'preview'
export type DockOpenTabRequest = { tab: DockTab }

const BOT_PILL_TABS = [
  { tab: 'bot_items' as const, icon: House, zh: '主页', en: 'Home' },
  { tab: 'bot_pages' as const, icon: LayoutDashboard, zh: '看板', en: 'Pages' },
  { tab: 'bot_memory' as const, icon: Brain, zh: '记忆', en: 'Memory' },
  { tab: 'bot_chats' as const, icon: MessageSquare, zh: '聊天', en: 'Chats' },
  { tab: 'files' as const, icon: Files, zh: '文件', en: 'Files' },
] as const

const BOT_DOCK_ENTRIES = [
  { tab: 'bot_items', key: 'i', icon: ListTodo, label: 'dockTabBotItems' },
  { tab: 'bot_pages', key: 'b', icon: LayoutDashboard, label: 'dockTabBotPages' },
  { tab: 'bot_memory', key: 'm', icon: Brain, label: 'dockTabBotMemory' },
  { tab: 'bot_settings', key: 's', icon: Settings2, label: 'dockTabBotSettings' },
] as const

// 启动页入口：单键直达（仅启动页可见时生效，输入框内不拦截）。
const BASE_DOCK_ENTRIES = [
  { tab: 'side_ask', key: 'e', icon: MessageCircleQuestion, label: 'dockTabSideAsk' },
  { tab: 'files', key: 'f', icon: FolderTree, label: 'dockTabFiles' },
  { tab: 'git', key: 'g', icon: GitBranch, label: 'dockTabGit' },
  { tab: 'pulls', key: 'p', icon: GitPullRequest, label: 'dockTabPullRequests' },
  { tab: 'terminal', key: 't', icon: Terminal, label: 'dockTabTerminal' },
  { tab: 'tasks', key: 'k', icon: Activity, label: 'dockTabTasks' },
  { tab: 'devices', key: 'd', icon: Smartphone, label: 'dockTabDevices' },
  { tab: 'preview', key: 'v', icon: Monitor, label: 'dockTabPreview' },
] as const

export const DOCK_MIN_WIDTH = 320
export const DOCK_MAX_WIDTH = 560
export const DOCK_DEFAULT_WIDTH = 360

export type DockRevealRequest = {
  path: string
  nonce: number
} | null

/** 工具卡片 → 右侧栏预览：点文件名预览文件（workdir 可以不同于文件树，如写到桌面的
 *  文件用其所在目录）；点 +N -N 徽标预览整份带色 diff；claude 提交计划时预览整份计划。 */
export type DockPreviewRequest =
  | { kind: 'file'; workdir: string; path: string; line?: number; readOnly?: boolean; nonce: number }
  | { kind: 'diff'; title: string; patch: string; truncated?: boolean; focusPath?: string; turnMessageId?: string; nonce: number }
  | { kind: 'markdown'; title: string; text: string; nonce: number }
  | null

type RightDockProps = {
  open: boolean
  /**
   * 工具栏并入窗口标题栏带（Windows / Linux）。为 true 时只往 `toolbarHost` 里 portal，绝不回退到 Dock 内联；
   * 标题栏在 Dock 收起时会卸载宿主节点，若按「宿主为空」判断会在淡出中的面板里冒出一行内联工具栏。
   */
  toolbarInTitlebar?: boolean
  toolbarHost?: HTMLDivElement | null
  width: number
  activeTab: DockTab
  openTabRequest: DockOpenTabRequest | null
  workdir: string
  lang: Lang
  /** 当前对话归属的 Bot id（非 Bot 对话为 null/undefined）。 */
  botId?: string | null
  onBotUpdated?: (botId: string) => void
  onBotDeleted?: (botId: string) => void
  /** 当前对话 id（任务页按对话隔离）。null = 还没有对话。 */
  conversationId: string | null
  conversationMessages?: readonly ChatMessage[]
  externalAgentId?: string
  treeExpanded: string[]
  revealRequest: DockRevealRequest
  previewRequest: DockPreviewRequest
  sideAskRequest?: DockSideAskRequest
  onSideAskRequestHandled?: (nonce: number) => void
  sideAskProviderId?: string
  sideAskModel?: string
  conversationTitle?: string
  subagent?: DockSubagent | null
  onBackFromSubagent?: () => void
  onOpenConversation?: (id: string) => void
  onSendPrompt?: (prompt: string) => void
  onToggleTab: (tab: DockTab) => void
  onOpenTabRequestHandled: (request: DockOpenTabRequest) => void
  onWidthChange: (width: number) => void
  onClose: () => void
  onTreeExpandedChange: (paths: string[]) => void
  onInsertMention?: (path: string) => void
  onRevealInTree: (path: string) => void
}

type TerminalPanelComponent = typeof import('./TerminalPanel').TerminalPanel

let terminalPanel: TerminalPanelComponent | null = null
let terminalPanelLoad: Promise<TerminalPanelComponent> | null = null

/** xterm + WebGL 约 440 KB，独立分包。加载失败后清空记录，下次打开终端时重试。 */
function loadTerminalPanel(): Promise<TerminalPanelComponent> {
  terminalPanelLoad ??= import('./TerminalPanel').then((module) => {
    terminalPanel = module.TerminalPanel
    return module.TerminalPanel
  }, (error: unknown) => {
    terminalPanelLoad = null
    throw error
  })
  return terminalPanelLoad
}

/**
 * Dock 挂载后空闲时预取终端代码，预取完成后首次点开终端同步渲染；
 * 预取前就点开则加载完成后显示。返回 null 表示代码尚未就绪。
 */
function useTerminalPanel(dockOpen: boolean, active: boolean, lang: Lang): TerminalPanelComponent | null {
  const [loaded, setLoaded] = useState(() => terminalPanel)
  // 预取只会把模块缓存从空变为已加载；渲染时直接读取，点开终端的那次渲染就能用上。
  const component = loaded ?? terminalPanel
  useEffect(() => {
    if (terminalPanel || !dockOpen) return
    return scheduleIdleTask(() => { loadTerminalPanel().catch(() => {}) })
  }, [dockOpen])
  useEffect(() => {
    if (component || !active) return
    let current = true
    loadTerminalPanel().then((next) => {
      if (current) setLoaded(() => next)
    }, (error: unknown) => {
      console.error('[dock] terminal failed to load', error)
      if (current) notifyError(i18n[lang].dockTerminalLoadFailed)
    })
    return () => { current = false }
  }, [active, component, lang])
  return component
}

function BotNeedsYouBadge({ botId }: { botId: string }) {
  const { bots } = useBotsSnapshot()
  const count = findBotById(bots, botId)?.needsYouCount ?? 0
  if (count <= 0) return null
  return (
    <span className="rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[10.5px] font-semibold tabular-nums text-amber-700 dark:text-amber-300">
      {count}
    </span>
  )
}

export const RightDock = memo(function RightDock({
  open,
  toolbarInTitlebar = false,
  toolbarHost,
  width,
  activeTab,
  openTabRequest,
  workdir,
  lang,
  botId,
  onBotUpdated,
  onBotDeleted,
  conversationId,
  conversationMessages,
  externalAgentId,
  conversationTitle,
  treeExpanded,
  revealRequest,
  previewRequest,
  sideAskRequest = null,
  onSideAskRequestHandled,
  sideAskProviderId = '',
  sideAskModel = '',
  subagent,
  onBackFromSubagent,
  onOpenConversation,
  onSendPrompt,
  onToggleTab,
  onOpenTabRequestHandled,
  onWidthChange,
  onClose,
  onTreeExpandedChange,
  onInsertMention,
  onRevealInTree,
}: RightDockProps) {
  const t = i18n[lang]
  const shellRef = useRef<HTMLElement>(null)
  const dragStateRef = useRef<{ startX: number; startWidth: number; width: number; raf: number } | null>(null)
  const stopResizeRef = useRef<(() => void) | null>(null)

  useEffect(() => () => {
    stopResizeRef.current?.()
  }, [])

  const handleResizeStart = useCallback(
    (e: ReactPointerEvent<HTMLDivElement>) => {
      e.preventDefault()
      stopResizeRef.current?.()
      const startWidth = shellRef.current?.getBoundingClientRect().width ?? width
      dragStateRef.current = { startX: e.clientX, startWidth, width: startWidth, raf: 0 }

      const applyWidth = (nextWidth: number) => {
        shellRef.current?.style.setProperty('--chat-dock-width', `${nextWidth}px`)
        toolbarHost?.parentElement?.style.setProperty('--chat-dock-width', `${nextWidth}px`)
      }

      const onMove = (moveEvent: PointerEvent) => {
        const state = dragStateRef.current
        if (!state) return
        // 左缘手柄：向左拖变宽。
        const delta = state.startX - moveEvent.clientX
        const nextWidth = Math.min(DOCK_MAX_WIDTH, Math.max(DOCK_MIN_WIDTH, Math.round(state.startWidth + delta)))
        state.width = nextWidth
        if (!state.raf) {
          state.raf = window.requestAnimationFrame(() => {
            state.raf = 0
            applyWidth(state.width)
          })
        }
      }
      const cleanup = (commit: boolean) => {
        window.removeEventListener('pointermove', onMove)
        window.removeEventListener('pointerup', onUp)
        window.removeEventListener('pointercancel', onCancel)
        window.removeEventListener('blur', onCancel)
        stopResizeRef.current = null
        const state = dragStateRef.current
        dragStateRef.current = null
        if (!state) return
        if (state.raf) window.cancelAnimationFrame(state.raf)
        if (commit) {
          applyWidth(state.width)
          if (state.width !== Math.round(startWidth)) onWidthChange(state.width)
        }
      }
      const onUp = () => cleanup(true)
      const onCancel = () => cleanup(true)
      stopResizeRef.current = () => cleanup(false)
      window.addEventListener('pointermove', onMove)
      window.addEventListener('pointerup', onUp)
      window.addEventListener('pointercancel', onCancel)
      window.addEventListener('blur', onCancel)
    },
    [width, onWidthChange, toolbarHost],
  )

  const dockEntries = useMemo(
    () => (botId ? [...BOT_DOCK_ENTRIES, ...BASE_DOCK_ENTRIES] : BASE_DOCK_ENTRIES),
    [botId],
  )

  // 启动页：没有已打开面板，或点了 + 时显示；此时所有面板都不算活动。
  const [openTabs, setOpenTabs] = useState<DockTab[]>([])
  const [launcher, setLauncher] = useState(false)
  const lastSeededBotIdRef = useRef<string | null>(null)
  useEffect(() => {
    if (!botId) {
      lastSeededBotIdRef.current = null
      return
    }
    if (lastSeededBotIdRef.current === botId) return
    lastSeededBotIdRef.current = botId
    setOpenTabs((prev) => {
      const next = [...prev]
      for (const tab of ['bot_items', 'bot_pages', 'bot_memory', 'bot_settings'] as const) {
        if (!next.includes(tab)) next.unshift(tab)
      }
      // 保持顺序：事项 -> 看板 -> 记忆 -> 设置 在最前；切入 Bot 页面时不默认展示旁路提问
      const botOrder: DockTab[] = ['bot_items', 'bot_pages', 'bot_memory', 'bot_settings']
      const rest = next.filter((t) => !botOrder.includes(t) && t !== 'side_ask')
      return [...botOrder, ...rest]
    })
    setLauncher(false)
    if (!activeTab.startsWith('bot_') && activeTab !== 'files') {
      onToggleTab('bot_items')
    }
  }, [activeTab, botId, onToggleTab])

  const visibleOpenTabs = openTabs.filter((tab) => Boolean(botId) || !tab.startsWith('bot_'))
  const effectiveActiveTab: DockTab =
    !botId && activeTab.startsWith('bot_')
      ? (visibleOpenTabs[visibleOpenTabs.length - 1] ?? 'files')
      : botId && !activeTab.startsWith('bot_') && activeTab !== 'files' && !openTabs.includes(activeTab)
        ? 'bot_items'
        : activeTab
  const showLauncher = !botId && (launcher || visibleOpenTabs.length === 0)
  const shown = showLauncher ? null : effectiveActiveTab
  const filesActive = open && shown === 'files'
  const gitActive = open && shown === 'git'
  const pullsActive = open && shown === 'pulls'
  const terminalActive = open && shown === 'terminal'
  const selectedSubagent = open && shown === 'tasks' && subagent?.conversationId === conversationId ? subagent : null
  // PTY 和画布只在首次真正打开终端时创建，之后切标签保留会话。
  // Dock 折叠时即使记住了终端标签，也不能提前启动 shell。
  const [terminalMounted, setTerminalMounted] = useState(() => terminalActive)
  useEffect(() => {
    if (terminalActive) setTerminalMounted(true)
  }, [terminalActive])
  const TerminalPanel = useTerminalPanel(open, terminalActive, lang)
  // 折叠后仍挂载（用于滑出动画），卡片被负 margin 推到窗口外；不设 inert 的话 Tab 会聚焦到
  // 屏外按钮，浏览器为了露出焦点把 .chat-window-shell 横向滚走一个面板宽度。同 Sidebar 的做法。
  useLayoutEffect(() => {
    const el = shellRef.current
    if (el) el.inert = !open
  }, [open])
  const chooseEntry = useCallback(
    (tab: DockTab) => {
      setOpenTabs((prev) => (prev.includes(tab) ? prev : [...prev, tab]))
      setLauncher(false)
      onToggleTab(tab)
    },
    [onToggleTab],
  )
  const closeTab = (tab: DockTab) => {
    const next = openTabs.filter((x) => x !== tab)
    setOpenTabs(next)
    const nextVisible = next.filter((x) => Boolean(botId) || !x.startsWith('bot_'))
    if (effectiveActiveTab === tab && nextVisible.length) onToggleTab(nextVisible[nextVisible.length - 1])
  }
  useEffect(() => {
    if (!openTabRequest) return
    if (!open) return
    if (openTabRequest.tab.startsWith('bot_') && !botId) return
    if (activeTab !== openTabRequest.tab) {
      onToggleTab(openTabRequest.tab)
    }
    setOpenTabs((prev) => (prev.includes(openTabRequest.tab) ? prev : [...prev, openTabRequest.tab]))
    setLauncher(false)
    onOpenTabRequestHandled(openTabRequest)
  }, [activeTab, botId, open, openTabRequest, onOpenTabRequestHandled, onToggleTab])
  useEffect(() => {
    if (!open || !showLauncher) return
    const onKey = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey || e.altKey) return
      if ((e.target as HTMLElement | null)?.closest('input,textarea,[contenteditable]')) return
      const hit = dockEntries.find((entry) => entry.key === e.key.toLowerCase())
      if (!hit) return
      e.preventDefault()
      chooseEntry(hit.tab)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [open, showLauncher, chooseEntry, dockEntries])
  const toolbar = botId ? (
      <div
        className={`flex shrink-0 items-center justify-between gap-1 border-b border-[color-mix(in_srgb,var(--text)_8%,transparent)] ${
          toolbarInTitlebar ? 'min-h-10 px-2 py-1' : 'h-[52px] pl-2.5 pr-3'
        }`}
        data-tauri-drag-region
      >
        <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden">
          {BOT_PILL_TABS.map(({ tab, icon: Icon, zh: labelZh, en: labelEn }) => {
            const isTabActive =
              shown === tab || (tab === 'bot_items' && shown === 'bot_settings')
            return (
              <button
                key={tab}
                type="button"
                aria-pressed={isTabActive}
                onClick={() => chooseEntry(tab)}
                className={`kv-bot-ghost-hover inline-flex shrink-0 items-center gap-1.5 rounded-[9px] px-2.5 py-1.5 text-[12.5px] ${
                  isTabActive
                    ? 'is-selected font-medium text-[var(--text)]'
                    : 'text-[var(--text-muted)] hover:text-[var(--text)]'
                }`}
              >
                <Icon size={14} strokeWidth={1.8} />
                <span>{lang === 'zh' ? labelZh : labelEn}</span>
                {tab === 'bot_items' && <BotNeedsYouBadge botId={botId} />}
              </button>
            )
          })}
        </div>
        {!toolbarInTitlebar && (
          <IconButton
            label={t.dockClose}
            size="sm"
            variant="ghost"
            className="group shrink-0"
            aria-expanded={open}
            onClick={onClose}
          >
            <SidebarToggleIcon side="right" open={open} />
          </IconButton>
        )}
      </div>
  ) : (
      /* 原生标题栏（macOS）下工具栏留在 Dock 内，与主区 52px 顶栏同高、同右缩进，
         开合按钮从主区顶栏移到这里时位置不变。并入标题栏带时沿用带的高度。 */
      <div
        className={`flex shrink-0 items-center gap-1 ${toolbarInTitlebar ? 'min-h-10 px-2 py-1' : 'h-[52px] pl-2 pr-3'}`}
        data-tauri-drag-region
      >
        <IconButton label={t.dockNewTab} size="sm" variant="ghost" onClick={() => setLauncher(true)}>
          <Plus size={14} />
        </IconButton>
        {/* data-dock-tabs：工具栏在 Windows/Linux 会 portal 到标题栏带，测试与自动化按这个钩子定位页签。 */}
        <div data-dock-tabs className="custom-scrollbar flex min-w-0 flex-1 items-center gap-1 overflow-x-auto">
        {visibleOpenTabs.map((tab) => {
          const entry = dockEntries.find((x) => x.tab === tab)
          if (!entry) return null
          const Icon = entry.icon
          return (
            <div
              key={tab}
              className={`flex shrink-0 items-center gap-1 rounded-lg pl-2.5 pr-1 text-[12px] transition-colors ${
                shown === tab
                  ? 'bg-accent-soft font-medium text-foreground'
                  : 'text-neutral-600 hover:bg-neutral-500/8 hover:text-foreground'
              }`}
            >
              <button type="button" className="flex items-center gap-1.5 py-1.5" onClick={() => chooseEntry(tab)}>
                <Icon size={13} strokeWidth={1.75} />
                {t[entry.label]}
              </button>
              <button
                type="button"
                aria-label={t.dockClose}
                className="rounded p-1 opacity-60 hover:opacity-100"
                onClick={() => closeTab(tab)}
              >
                <X size={11} />
              </button>
            </div>
          )
        })}
        </div>
        {!toolbarInTitlebar && <IconButton label={t.dockClose} size="sm" variant="ghost" className="group" aria-expanded={open} onClick={onClose}>
          <SidebarToggleIcon side="right" open={open} />
        </IconButton>}
      </div>
  )
  return (
    <aside
      ref={shellRef}
      className={`chat-dock-shell relative flex min-h-0 shrink-0 flex-col overflow-hidden${open ? '' : ' is-collapsed'}`}
      style={{ ['--chat-dock-width' as string]: `${width}px` }}
      aria-hidden={!open}
    >
      {/* 左缘拖拽手柄 */}
      <div
        className="absolute bottom-0 left-0 top-0 z-20 w-[6px] cursor-col-resize"
        onPointerDown={handleResizeStart}
      />

      {toolbarInTitlebar ? (open && toolbarHost && createPortal(toolbar, toolbarHost)) : toolbar}

      {showLauncher && (
        <div className="chat-dock-launcher custom-scrollbar">
          <div className="chat-dock-launcher-content">
            <h2 className="chat-dock-launcher-title">{t.dockLauncherTitle}</h2>
            {dockEntries.map(({ tab, key, icon: Icon, label }) => (
              <button
                key={tab}
                type="button"
                className="chat-dock-launcher-entry"
                aria-keyshortcuts={key}
                onClick={() => chooseEntry(tab)}
              >
                <Icon size={16} strokeWidth={1.75} aria-hidden="true" />
                <span>{t[label]}</span>
                <kbd>{key}</kbd>
              </button>
            ))}
          </div>
        </div>
      )}

      {botId && (
        <>
          <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'bot_items'}>
            <BotItemsPanel
              key={botId}
              botId={botId}
              active={open && shown === 'bot_items'}
              lang={lang}
              onOpenConversation={onOpenConversation}
              onOpenSettings={() => chooseEntry('bot_settings')}
            />
          </div>
          <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'bot_pages'}>
            <BotPagesPanel
              key={botId}
              botId={botId}
              active={open && shown === 'bot_pages'}
              lang={lang}
              onSendPrompt={onSendPrompt}
            />
          </div>
          <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'bot_memory'}>
            <BotSoulMemoryPanel
              botId={botId}
              active={open && shown === 'bot_memory'}
              lang={lang}
            />
          </div>
          <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'bot_chats'}>
            <BotChatsPanel
              key={botId}
              botId={botId}
              active={open && shown === 'bot_chats'}
              currentConversationId={conversationId}
              lang={lang}
              onOpenConversation={onOpenConversation}
            />
          </div>
          <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'bot_settings'}>
            <BotSettingsPanel
              botId={botId}
              active={open && shown === 'bot_settings'}
              lang={lang}
              onBack={() => chooseEntry('bot_items')}
              onBotUpdated={onBotUpdated}
              onBotDeleted={onBotDeleted}
            />
          </div>
        </>
      )}

      {/* 文件 / Git / PR / 终端保留面板；后台任务仅在任务页可见时读取。 */}
      <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'files'}>
        <FileTreePanel
          workdir={workdir}
          active={filesActive}
          lang={lang}
          conversationId={conversationId}
          conversationMessages={conversationMessages}
          expandedPaths={treeExpanded}
          onExpandedChange={onTreeExpandedChange}
          revealPath={revealRequest?.path ?? null}
          revealNonce={revealRequest?.nonce ?? 0}
          previewRequest={previewRequest}
          onInsertMention={onInsertMention}
        />
      </div>
      <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'git'}>
        <GitPanel workdir={workdir} active={gitActive} lang={lang} onRevealInTree={onRevealInTree} />
      </div>
      <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'pulls'}>
        <PullRequestsPanel workdir={workdir} conversationId={conversationId} active={pullsActive} lang={lang} />
      </div>
      <div className="flex min-h-0 flex-1 flex-col" hidden={shown !== 'terminal'}>
        {terminalMounted && TerminalPanel && (
          <TerminalPanel workdir={workdir} active={terminalActive} lang={lang} />
        )}
      </div>
      <div data-task-scroll className="flex min-h-0 flex-1 flex-col overflow-y-auto custom-scrollbar" hidden={shown !== 'tasks'}>
        {selectedSubagent ? <SubagentSidebar key={JSON.stringify([selectedSubagent.conversationId, selectedSubagent.agentId])}
          target={selectedSubagent} conversationTitle={conversationTitle} onBack={onBackFromSubagent} /> : <BackgroundTasksPanel
          active={open && shown === 'tasks'}
          lang={lang}
          conversationId={conversationId}
          conversationMessages={conversationMessages}
          externalAgentId={externalAgentId}
          onOpenConversation={onOpenConversation}
        />}
      </div>
      {open && shown === 'side_ask' && (
        <SideAskPanel
          active={open && shown === 'side_ask'}
          lang={lang}
          conversationId={conversationId}
          defaultProviderId={sideAskProviderId}
          defaultModel={sideAskModel}
          request={sideAskRequest}
          onRequestHandled={onSideAskRequestHandled}
          onBack={botId ? () => chooseEntry('bot_items') : undefined}
        />
      )}
      {open && shown === 'devices' && <DevicePanel conversationId={conversationId} lang={lang} />}
      {open && shown === 'preview' && <PreviewPanel conversationId={conversationId} lang={lang} />}
    </aside>
  )
})
