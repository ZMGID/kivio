import { memo, useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  Brain,
  ChevronRight,
  Clock,
  FolderOpen,
  ListTodo,
  MoreHorizontal,
  Pause,
  Pencil,
  Play,
  Plus,
  Settings2,
  SquarePen,
  Trash2,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type { BotCreatedResult, BotSummary } from '../../api/botContracts'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { confirmDialog } from '../../components/dialogQueue'
import type { Lang } from '../../components/i18n'
import { applyIdOrder, moveIdToIndex } from '../../utils/pointerReorder'
import { useInsertionReorder } from '../../utils/insertionReorder'
import { ConversationList, type SidebarWaitKind } from '../ConversationList'
import type { ConversationMenuAnchor } from '../ConversationContextMenu'
import type { ConversationSelectionScope } from '../Sidebar'
import { applyConversationPins, withPinAt, type ConversationPin } from '../conversationPins'
import { ChatDockTabContext } from '../dock/dockPreview'
import type { DockTab } from '../dock/RightDock'
import type { ConversationRunMark } from '../hooks/useConversationRunMarks'
import type { ConversationListItem } from '../types'
import { useClampedMenuPosition } from '../useClampedMenuPosition'
import { useCloseAnimation } from '../useCloseAnimation'
import { BotAvatar } from './BotAvatar'
import { NewBotModal } from './NewBotModal'
import { botErrorMessage, refreshBotsSnapshot, setBotsSnapshotLocal, useBotsSnapshot } from './botsStore'

const EMPTY_PROJECTS: never[] = []
const EMPTY_SETS: never[] = []
const NOOP_ASYNC = async () => {}
const TOPIC_PREVIEW_LIMIT = 5
const BOTS_COLLAPSED_STORAGE_KEY = 'kivio-chat-sidebar-bots-collapsed'

function partitionPinnedFirst(conversations: ConversationListItem[]): ConversationListItem[] {
  const pinned: ConversationListItem[] = []
  const rest: ConversationListItem[] = []
  for (const item of conversations) {
    if (item.pinned) pinned.push(item)
    else rest.push(item)
  }
  return pinned.length === 0 ? conversations : [...pinned, ...rest]
}

function getRememberedBotsCollapsed(): boolean {
  try {
    return window.localStorage?.getItem(BOTS_COLLAPSED_STORAGE_KEY) === '1'
  } catch {
    return false
  }
}

function rememberBotsCollapsed(collapsed: boolean) {
  try {
    window.localStorage?.setItem(BOTS_COLLAPSED_STORAGE_KEY, collapsed ? '1' : '0')
  } catch {
    // ignore storage errors
  }
}

function BotContextMenu({
  bot,
  anchor,
  lang,
  onOpenHome,
  onRename,
  onNewTopic,
  onOpenDockTab,
  onTogglePause,
  onOpenFolder,
  onDelete,
  onClose: onCloseProp,
}: {
  bot: BotSummary
  anchor: ConversationMenuAnchor
  lang: Lang
  onOpenHome: () => void
  onRename: () => void
  onNewTopic: () => void
  onOpenDockTab: (tab: DockTab) => void
  onTogglePause: () => void
  onOpenFolder: () => void
  onDelete: () => void
  onClose: () => void
}) {
  const zh = lang === 'zh'
  const menuRef = useRef<HTMLDivElement>(null)
  const pos = useClampedMenuPosition(menuRef, anchor)
  const { closing, startClose, onAnimationEnd } = useCloseAnimation(onCloseProp)
  const onClose = startClose

  useEffect(() => {
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node
      if (menuRef.current?.contains(target)) return
      onClose()
    }
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
    }
  }, [onClose])

  return createPortal(
    <div
      ref={menuRef}
      className={`kv-menu ${closing ? 'chat-motion-popover-out' : 'chat-motion-popover chat-motion-menu-cascade'} fixed z-[200] min-w-[188px]`}
      style={{ left: pos.left, top: pos.top }}
      role="menu"
      onAnimationEnd={onAnimationEnd}
    >
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenHome()
          onClose()
        }}
      >
        <SquarePen strokeWidth={1.75} />
        {zh ? '打开主对话' : 'Open Home Chat'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onRename()
          onClose()
        }}
      >
        <Pencil strokeWidth={1.75} />
        {zh ? '重命名' : 'Rename'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onNewTopic()
          onClose()
        }}
      >
        <Plus strokeWidth={1.75} />
        {zh ? '新建子话题' : 'New Topic Chat'}
      </button>
      <div className="my-1 border-t border-[var(--theme-surface-border)]" />
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_items')
          onClose()
        }}
      >
        <ListTodo strokeWidth={1.75} />
        {zh ? '事项看板' : 'Items Board'}
        {bot.needsYouCount > 0 && (
          <span className="ml-auto rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-semibold text-amber-700 dark:text-amber-300">
            {bot.needsYouCount}
          </span>
        )}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_memory')
          onClose()
        }}
      >
        <Brain strokeWidth={1.75} />
        {zh ? '记忆与灵魂' : 'Soul & Memory'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenDockTab('bot_settings')
          onClose()
        }}
      >
        <Settings2 strokeWidth={1.75} />
        {zh ? 'Bot 设置' : 'Bot Settings'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onTogglePause()
          onClose()
        }}
      >
        {bot.paused ? <Play strokeWidth={1.75} /> : <Pause strokeWidth={1.75} />}
        {bot.paused ? (zh ? '恢复运行' : 'Resume Bot') : zh ? '暂停此 Bot' : 'Pause Bot'}
      </button>
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item"
        onClick={() => {
          onOpenFolder()
          onClose()
        }}
      >
        <FolderOpen strokeWidth={1.75} />
        {zh ? '打开家目录' : 'Open Home Folder'}
      </button>
      <div className="my-1 border-t border-[var(--theme-surface-border)]" />
      <button
        type="button"
        role="menuitem"
        className="kv-menu-item kv-menu-item--danger"
        onClick={() => {
          onDelete()
          onClose()
        }}
      >
        <Trash2 strokeWidth={1.75} />
        {zh ? '删除 Bot…' : 'Delete Bot…'}
      </button>
    </div>,
    document.body,
  )
}

export interface SidebarBotsSectionProps {
  lang: Lang
  conversations: ConversationListItem[]
  conversationPins: Record<string, ConversationPin[]>
  onSaveConversationPins: (groupId: string, nextPins: ConversationPin[]) => void
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, SidebarWaitKind>
  titleGeneratingConversationIds?: ReadonlySet<string>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  scheduledTaskNamesByConversation?: ReadonlyMap<string, string[]>
  onSelectConversation: (
    id: string,
    conversation?: ConversationListItem,
    scope?: ConversationSelectionScope,
  ) => void
  onOpenInPopout?: (conversationId: string) => void | Promise<void>
  onRenameConversation: (id: string, title: string) => Promise<void>
  onRegenerateConversationTitle: (id: string, title?: string) => Promise<void>
  onTogglePinConversation: (id: string, pinned: boolean) => Promise<void>
  onArchiveConversation: (id: string) => Promise<void>
  onExportConversation: (id: string, title: string) => Promise<void>
  onDeleteConversation: (id: string) => Promise<void>
  onConversationDeleted?: (id: string) => void
  onSidebarMutated: () => void
}

export const SidebarBotsSection = memo(function SidebarBotsSection({
  lang,
  conversations,
  conversationPins,
  onSaveConversationPins,
  currentConversationId,
  generatingConversationIds = new Set(),
  waitingConversations,
  titleGeneratingConversationIds,
  conversationRunMarks,
  scheduledTaskNamesByConversation,
  onSelectConversation,
  onOpenInPopout,
  onRenameConversation,
  onRegenerateConversationTitle,
  onTogglePinConversation,
  onArchiveConversation,
  onExportConversation,
  onDeleteConversation,
  onConversationDeleted,
  onSidebarMutated,
}: SidebarBotsSectionProps) {
  const zh = lang === 'zh'
  const showDockTab = useContext(ChatDockTabContext)
  const { bots } = useBotsSnapshot()
  const [sectionCollapsed, setSectionCollapsed] = useState(getRememberedBotsCollapsed)
  const [expandedBotIds, setExpandedBotIds] = useState<Set<string>>(() => new Set())
  const [showAllTopicBotIds, setShowAllTopicBotIds] = useState<Set<string>>(() => new Set())
  const [newBotOpen, setNewBotOpen] = useState(false)
  const [menuState, setMenuState] = useState<{ botId: string; anchor: ConversationMenuAnchor } | null>(null)
  const [renamingBotId, setRenamingBotId] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const renameInputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)

  const botIds = useMemo(() => bots.map((b) => b.id), [bots])

  const botDrag = useInsertionReorder({
    listRef,
    rowSelector: '.kv-bot-sidebar-group',
    onDrop: (id, toIndex) => {
      const nextIds = moveIdToIndex(botIds, id, toIndex)
      setBotsSnapshotLocal({ bots: applyIdOrder(bots, nextIds) })
      void api.botsReorder(nextIds).catch((err) => {
        notifyError(botErrorMessage(err))
        void refreshBotsSnapshot()
      })
    },
  })

  const topicDrag = useInsertionReorder({
    listRef,
    rowSelector: '.kv-conv-row',
    onDrop: (id, toIndex, groupId) => {
      if (!groupId) return
      const nextPins = withPinAt(conversationPins[groupId] ?? [], id, toIndex)
      onSaveConversationPins(groupId, nextPins)
    },
  })

  const topicReorderFor = useCallback(
    (botId: string) => ({
      scopeId: `bot:${botId}`,
      draggingId: topicDrag.draggingId,
      startDrag: topicDrag.startDrag,
    }),
    [topicDrag.draggingId, topicDrag.startDrag],
  )

  const topicsByBot = useMemo(() => {
    const map = new Map<string, ConversationListItem[]>()
    for (const bot of bots) {
      const raw = conversations.filter((conv) => {
        const bId = conv.bot_id ?? conv.botId ?? null
        return bId === bot.id && conv.id !== bot.homeConversationId
      })
      const pinScope = `bot:${bot.id}`
      map.set(
        bot.id,
        partitionPinnedFirst(applyConversationPins(raw, conversationPins[pinScope] ?? [])),
      )
    }
    return map
  }, [bots, conversationPins, conversations])

  useEffect(() => {
    if (!currentConversationId) return
    const activeConv = conversations.find((c) => c.id === currentConversationId)
    const activeBotId = activeConv?.bot_id ?? activeConv?.botId ?? null
    if (!activeBotId) return
    const owner = bots.find((b) => b.id === activeBotId)
    if (owner && owner.homeConversationId !== currentConversationId) {
      setExpandedBotIds((prev) => {
        if (prev.has(owner.id)) return prev
        const next = new Set(prev)
        next.add(owner.id)
        return next
      })
    }
  }, [bots, conversations, currentConversationId])

  useEffect(() => {
    if (renamingBotId) {
      window.setTimeout(() => {
        renameInputRef.current?.focus()
        renameInputRef.current?.select()
      }, 15)
    }
  }, [renamingBotId])

  const totalNeedsYou = useMemo(
    () => bots.reduce((sum, b) => sum + (b.needsYouCount || 0), 0),
    [bots],
  )

  const startRenameBot = useCallback((bot: BotSummary) => {
    setRenamingBotId(bot.id)
    setRenameDraft(bot.name)
  }, [])

  const commitRenameBot = useCallback(
    async (bot: BotSummary) => {
      const trimmed = renameDraft.trim()
      setRenamingBotId(null)
      if (!trimmed || trimmed === bot.name) return
      try {
        await api.botsUpdate(bot.id, { name: trimmed })
        await refreshBotsSnapshot()
        onSidebarMutated()
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [onSidebarMutated, renameDraft],
  )

  const openBotHome = useCallback(
    async (bot: BotSummary) => {
      try {
        if (bot.homeConversationId) {
          onSelectConversation(bot.homeConversationId, undefined, { project: null, set: null })
          return
        }
        const { conversation } = await api.botsOpenHomeChat(bot.id)
        onSidebarMutated()
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [onSelectConversation, onSidebarMutated],
  )

  const createBotTopic = useCallback(
    async (bot: BotSummary) => {
      try {
        const { conversation } = await api.botsCreateTopicChat(bot.id)
        setExpandedBotIds((prev) => {
          const next = new Set(prev)
          next.add(bot.id)
          return next
        })
        onSidebarMutated()
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [onSelectConversation, onSidebarMutated],
  )

  const openBotDockSurface = useCallback(
    async (bot: BotSummary, tab: DockTab) => {
      const activeConv = conversations.find((c) => c.id === currentConversationId)
      const alreadyInBot =
        (Boolean(bot.homeConversationId) && currentConversationId === bot.homeConversationId)
        || (activeConv?.bot_id ?? activeConv?.botId) === bot.id
      if (!alreadyInBot) {
        await openBotHome(bot)
      }
      showDockTab?.(tab)
    },
    [conversations, currentConversationId, openBotHome, showDockTab],
  )

  const toggleBotPaused = useCallback(async (bot: BotSummary) => {
    try {
      await api.botsUpdate(bot.id, { paused: !bot.paused })
      await refreshBotsSnapshot()
    } catch (err) {
      notifyError(botErrorMessage(err))
    }
  }, [])

  const deleteBot = useCallback(
    async (bot: BotSummary) => {
      const ok = await confirmDialog({
        message: zh
          ? `确定删除数字员工「${bot.name}」吗？它的对话与事项记录将被清理（家目录默认保留在磁盘上以防误删）。`
          : `Delete bot "${bot.name}"? Its chats and items will be removed (its home folder is kept on disk).`,
        confirmLabel: zh ? '删除' : 'Delete',
        danger: true,
      })
      if (!ok) return
      try {
        const activeConv = conversations.find((c) => c.id === currentConversationId)
        const activeBelongsToBot =
          (activeConv?.bot_id ?? activeConv?.botId) === bot.id
          || currentConversationId === bot.homeConversationId
        await api.botsDelete(bot.id, false)
        if (activeBelongsToBot && currentConversationId) {
          onConversationDeleted?.(currentConversationId)
        }
        await refreshBotsSnapshot()
        onSidebarMutated()
      } catch (err) {
        notifyError(botErrorMessage(err))
      }
    },
    [conversations, currentConversationId, onConversationDeleted, onSidebarMutated, zh],
  )

  const handleBotCreated = useCallback(
    (result: BotCreatedResult) => {
      setNewBotOpen(false)
      if (sectionCollapsed) {
        setSectionCollapsed(false)
        rememberBotsCollapsed(false)
      }
      void refreshBotsSnapshot()
      onSidebarMutated()
      onSelectConversation(result.homeConversation.id, undefined, { project: null, set: null })
    },
    [onSelectConversation, onSidebarMutated, sectionCollapsed],
  )

  const dragGhost = useMemo(() => {
    if (botDrag.draggingId && botDrag.ghostPos) {
      const bot = bots.find((b) => b.id === botDrag.draggingId)
      if (bot) return { label: bot.name, ...botDrag.ghostPos }
    }
    if (topicDrag.draggingId && topicDrag.ghostPos) {
      const conv = conversations.find((c) => c.id === topicDrag.draggingId)
      if (conv) return { label: conv.title || (zh ? '未命名话题' : 'Untitled'), ...topicDrag.ghostPos }
    }
    return null
  }, [botDrag, bots, conversations, topicDrag, zh])

  const menuBot = menuState ? bots.find((b) => b.id === menuState.botId) : undefined

  const collapsedPreviewBots = useMemo(() => {
    if (!sectionCollapsed || bots.length === 0) return []
    return [...bots]
      .sort((a, b) => {
        const aScore =
          (a.needsYouCount > 0 ? 100 : 0)
          + ((a.homeConversationId && generatingConversationIds.has(a.homeConversationId)) ? 40 : 0)
          + (a.workingCount > 0 ? 10 : 0)
        const bScore =
          (b.needsYouCount > 0 ? 100 : 0)
          + ((b.homeConversationId && generatingConversationIds.has(b.homeConversationId)) ? 40 : 0)
          + (b.workingCount > 0 ? 10 : 0)
        return bScore - aScore
      })
      .slice(0, 5)
  }, [bots, generatingConversationIds, sectionCollapsed])

  return (
    <>
      <section
        className="shrink-0 border-b border-[var(--theme-surface-border)] px-2 pb-1.5 pt-2"
        aria-label="Bots"
        data-tauri-drag-region="false"
      >
        <div className="flex items-center justify-between gap-1">
          <div className="flex min-w-0 flex-1 items-center gap-1.5">
            <button
              type="button"
              onClick={() => {
                const next = !sectionCollapsed
                setSectionCollapsed(next)
                rememberBotsCollapsed(next)
              }}
              className="flex shrink-0 items-center gap-1 rounded-md px-1 py-0.5 text-[13px] font-semibold text-[var(--text)] transition-colors hover:bg-[var(--bg-hover)]"
              aria-expanded={!sectionCollapsed}
            >
              <ChevronRight
                size={13}
                strokeWidth={2}
                className={`shrink-0 text-[var(--text-muted)] transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-out)] ${
                  sectionCollapsed ? '' : 'rotate-90'
                }`}
              />
              <span>Bots</span>
              {sectionCollapsed && totalNeedsYou > 0 && (
                <span
                  aria-hidden="true"
                  className="kv-bot-pop ml-0.5 rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[10.5px] font-semibold tabular-nums text-amber-700 dark:text-amber-300"
                >
                  {totalNeedsYou}
                </span>
              )}
            </button>

            {sectionCollapsed && collapsedPreviewBots.length > 0 && (
              <div className="flex min-w-0 items-center -space-x-1 overflow-hidden py-0.5 pl-0.5">
                {collapsedPreviewBots.map((bot) => {
                  const running =
                    (Boolean(bot.homeConversationId) && generatingConversationIds.has(bot.homeConversationId!))
                    || (topicsByBot.get(bot.id) ?? []).some((c) => generatingConversationIds.has(c.id))
                  return (
                    <button
                      key={bot.id}
                      type="button"
                      title={bot.name}
                      onClick={() => void openBotHome(bot)}
                      className={`relative inline-flex shrink-0 items-center justify-center rounded-full transition-transform duration-[var(--kv-dur-fast)] ease-[var(--kv-ease-spring)] hover:z-10 hover:scale-110 ${
                        bot.avatar.kind === 'mascot'
                          ? ''
                          : 'ring-[1.5px] ring-[var(--theme-surface-soft)]'
                      } ${bot.needsYouCount > 0 && bot.avatar.kind !== 'mascot' ? 'ring-amber-500' : ''}`}
                    >
                      <BotAvatar
                        avatar={bot.avatar}
                        color={bot.color}
                        size={18}
                        paused={bot.paused}
                        halo={bot.avatar.kind === 'mascot'}
                        roundedFull
                      />
                      {bot.needsYouCount > 0 ? (
                        <span className="absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full border border-[var(--theme-surface)] bg-amber-500" />
                      ) : running ? (
                        <span className="absolute -bottom-0.5 -right-0.5 h-2 w-2 rounded-full border border-[var(--theme-surface)] bg-emerald-500 animate-pulse" />
                      ) : null}
                    </button>
                  )
                })}
              </div>
            )}
          </div>

          <IconButton
            size="sm"
            label={zh ? '新建 Bot' : 'New Bot'}
            onClick={() => setNewBotOpen(true)}
          >
            <Plus size={15} strokeWidth={2} />
          </IconButton>
        </div>

        <div className={`kv-bot-collapse ${sectionCollapsed ? '' : 'is-open'}`}>
          <div className="kv-bot-collapse-clip">
            <div ref={listRef} className="kv-bot-collapse-body relative space-y-0.5 pt-1">
              {(botDrag.lineTop ?? topicDrag.lineTop) !== null && (
                <div
                  className="kv-reorder-line"
                  style={{ top: `${botDrag.lineTop ?? topicDrag.lineTop ?? 0}px` }}
                />
              )}
              {dragGhost &&
                createPortal(
                  <div
                    className="kv-reorder-ghost"
                    style={{ left: `${dragGhost.x}px`, top: `${dragGhost.y}px` }}
                  >
                    {dragGhost.label}
                  </div>,
                  document.body,
                )}

              {bots.length === 0 ? (
                <button
                  type="button"
                  onClick={() => setNewBotOpen(true)}
                  className="kv-bot-empty-card group flex w-full items-center gap-2.5 rounded-lg px-2 py-1.5 text-left hover:bg-[var(--bg-hover)]"
                >
                  <span className="flex shrink-0 items-center -space-x-1.5 py-0.5">
                    <span className="kv-bot-trio-item kv-bot-trio-left">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'sunbird' }} color="#e07b18" size={20} halo />
                    </span>
                    <span className="kv-bot-trio-item kv-bot-trio-mid z-10">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'seahorse' }} color="#1d6bf0" size={22} halo />
                    </span>
                    <span className="kv-bot-trio-item kv-bot-trio-right">
                      <BotAvatar avatar={{ kind: 'mascot', id: 'otter' }} color="#1d8f65" size={20} halo />
                    </span>
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-[12.5px] font-medium text-[var(--text)]">
                      {zh ? '创建第一位数字员工' : 'Create your first Bot'}
                    </span>
                    <span className="block truncate text-[10.5px] text-[var(--text-muted)]">
                      {zh ? '独立记忆 · 事项跟进闭环' : 'Persistent memory & items'}
                    </span>
                  </span>
                </button>
              ) : (
              bots.map((bot) => {
                const topics = topicsByBot.get(bot.id) ?? []
                const expandedTopics = expandedBotIds.has(bot.id)
                const showAllTopics = showAllTopicBotIds.has(bot.id)
                const previewTopics = showAllTopics ? topics : topics.slice(0, TOPIC_PREVIEW_LIMIT)
                const homeId = bot.homeConversationId ?? undefined
                const isHomeActive = Boolean(homeId) && currentConversationId === homeId
                const isTopicActive = topics.some((c) => c.id === currentConversationId)
                const isBotGenerating =
                  (Boolean(homeId) && generatingConversationIds.has(homeId!))
                  || topics.some((c) => generatingConversationIds.has(c.id))
                const homeWait =
                  (homeId ? waitingConversations?.get(homeId) : undefined)
                  ?? (!expandedTopics
                    ? topics.map((t) => waitingConversations?.get(t.id)).find(Boolean)
                    : undefined)
                const homeRunMark = homeId ? conversationRunMarks?.get(homeId) : undefined
                const homeScheduleNames = homeId ? scheduledTaskNamesByConversation?.get(homeId) : undefined
                const isDragging = botDrag.draggingId === bot.id
                const isRenaming = renamingBotId === bot.id

                return (
                  <div
                    key={bot.id}
                    data-reorder-id={bot.id}
                    onPointerDown={(e) => {
                      if (!isRenaming) botDrag.startDrag(e, bot.id)
                    }}
                    className={`kv-bot-sidebar-group kv-sidebar-group${isDragging ? ' is-dragging' : ''}`}
                  >
                    <div
                      onContextMenu={(e) => {
                        e.preventDefault()
                        e.stopPropagation()
                        setMenuState({
                          botId: bot.id,
                          anchor: { left: e.clientX, top: e.clientY },
                        })
                      }}
                      className={`kv-sidebar-group-row group flex min-w-0 items-center rounded-lg pr-0.5 transition-colors ${
                        isHomeActive
                          ? 'bg-[var(--theme-surface-active)]'
                          : isTopicActive
                            ? 'bg-[var(--bg-hover)]'
                            : 'hover:bg-[var(--bg-hover)]'
                      }`}
                    >
                      {topics.length > 0 ? (
                        <button
                          type="button"
                          data-no-drag
                          onClick={(e) => {
                            e.stopPropagation()
                            setExpandedBotIds((prev) => {
                              const next = new Set(prev)
                              if (next.has(bot.id)) next.delete(bot.id)
                              else next.add(bot.id)
                              return next
                            })
                          }}
                          aria-label={expandedTopics ? (zh ? '收起子话题' : 'Collapse topics') : (zh ? '展开子话题' : 'Expand topics')}
                          aria-expanded={expandedTopics}
                          className="ml-1 flex h-5 w-4 shrink-0 items-center justify-center rounded text-[var(--text-muted)] hover:text-[var(--text)]"
                        >
                          <ChevronRight
                            size={12}
                            strokeWidth={2}
                            className={`transition-transform ${expandedTopics ? 'rotate-90' : ''}`}
                          />
                        </button>
                      ) : (
                        <span className="ml-1 h-5 w-4 shrink-0" aria-hidden="true" />
                      )}

                      {isRenaming ? (
                        <div className="flex min-w-0 flex-1 items-center gap-2 py-1 pl-1 pr-1" data-no-drag>
                          <BotAvatar avatar={bot.avatar} color={bot.color} size={22} paused={bot.paused} />
                          <input
                            ref={renameInputRef}
                            type="text"
                            maxLength={64}
                            value={renameDraft}
                            onChange={(e) => setRenameDraft(e.target.value)}
                            onBlur={() => void commitRenameBot(bot)}
                            onKeyDown={(e) => {
                              if (e.key === 'Enter') {
                                e.preventDefault()
                                void commitRenameBot(bot)
                              } else if (e.key === 'Escape') {
                                e.preventDefault()
                                setRenamingBotId(null)
                              }
                            }}
                            className="min-w-0 flex-1 rounded border border-[var(--accent)] bg-[var(--theme-surface)] px-1.5 py-0.5 text-[12.5px] font-medium text-[var(--text)] outline-none"
                          />
                        </div>
                      ) : (
                        <button
                          type="button"
                          onClick={() => void openBotHome(bot)}
                          onDoubleClick={() => startRenameBot(bot)}
                          title={bot.soulSummary ? `${bot.name} — ${bot.soulSummary}` : bot.name}
                          className={`flex min-w-0 flex-1 items-center gap-2 py-1.5 pl-1 pr-1 text-left text-[13px] ${
                            isHomeActive ? 'font-semibold text-[var(--text)]' : 'font-medium text-[var(--text)]'
                          }`}
                        >
                          <span className="relative shrink-0">
                            <BotAvatar
                              avatar={bot.avatar}
                              color={bot.color}
                              size={22}
                              paused={bot.paused}
                              cutout={Boolean(homeWait)}
                            />
                            {homeWait ? (
                              <span
                                className="absolute -bottom-0.5 -right-0.5 h-2.5 w-2.5 rounded-full bg-amber-500 animate-pulse"
                                title={zh ? '等待你的权限确认或回答' : 'Waiting for approval'}
                              />
                            ) : null}
                          </span>
                          <span className="min-w-0 flex-1 truncate">{bot.name}</span>

                          {bot.paused ? (
                            <span className="shrink-0 rounded bg-[var(--theme-surface-active)] px-1.5 py-0.5 text-[10.5px] font-medium text-[var(--text-muted)]">
                              {zh ? '暂停' : 'Paused'}
                            </span>
                          ) : isBotGenerating ? (
                            <span
                              className="inline-flex h-3.5 w-3.5 shrink-0 items-center justify-center"
                              aria-label={zh ? '运行中' : 'Running'}
                              title={zh ? '数字员工正在处理' : 'Bot is working'}
                            >
                              <span className="kv-bot-spin h-3 w-3 rounded-full border-[1.75px] border-emerald-500/30 border-t-emerald-500" />
                            </span>
                          ) : bot.needsYouCount > 0 ? (
                            <span
                              onClick={(e) => {
                                e.stopPropagation()
                                void openBotDockSurface(bot, 'bot_items')
                              }}
                              title={zh ? '有事项等待你拍板' : 'Items need your input'}
                              className="kv-bot-pop shrink-0 rounded-full bg-amber-500/15 px-1.5 py-0.5 text-[10.5px] font-semibold tabular-nums text-amber-700 transition-colors hover:bg-amber-500/25 dark:text-amber-300"
                            >
                              {bot.needsYouCount}
                            </span>
                          ) : bot.workingCount > 0 ? (
                            <span
                              title={zh ? `${bot.workingCount} 项推进中` : `${bot.workingCount} working`}
                              className="kv-bot-pop shrink-0 rounded-full bg-sky-500/12 px-1.5 py-0.5 text-[10.5px] font-medium tabular-nums text-sky-700 dark:text-sky-300"
                            >
                              {bot.workingCount}
                            </span>
                          ) : homeRunMark === 'failed' ? (
                            <span
                              title={zh ? '主对话上一轮执行异常' : 'Last run failed'}
                              className="h-1.5 w-1.5 shrink-0 rounded-full bg-red-500"
                            />
                          ) : !isHomeActive && (homeRunMark === 'unread' || bot.unseenItemActivity) ? (
                            <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-blue-500" aria-hidden="true" />
                          ) : homeScheduleNames && homeScheduleNames.length > 0 ? (
                            <span
                              title={homeScheduleNames.join(' · ')}
                              className="shrink-0 text-[var(--text-muted)]"
                            >
                              <Clock size={11} strokeWidth={1.9} />
                            </span>
                          ) : null}
                        </button>
                      )}

                      {!isRenaming && (
                        <>
                          <IconButton
                            size="xs"
                            data-no-drag
                            onClick={(e) => {
                              e.stopPropagation()
                              const rect = e.currentTarget.getBoundingClientRect()
                              setMenuState({
                                botId: bot.id,
                                anchor: { left: Math.max(8, rect.right - 180), top: rect.bottom + 4 },
                              })
                            }}
                            className={`shrink-0 transition-opacity duration-[var(--kv-dur-fast)] ${
                              menuState?.botId === bot.id ? 'opacity-100' : 'opacity-0 group-hover:opacity-100'
                            }`}
                            label={zh ? 'Bot 菜单' : 'Bot actions'}
                          >
                            <MoreHorizontal size={14} />
                          </IconButton>

                          <IconButton
                            size="xs"
                            data-no-drag
                            onClick={(e) => {
                              e.stopPropagation()
                              void createBotTopic(bot)
                            }}
                            className="shrink-0 opacity-0 transition-opacity duration-[var(--kv-dur-fast)] group-hover:opacity-100"
                            label={zh ? '新建子话题' : 'New topic'}
                          >
                            <SquarePen size={13} strokeWidth={1.75} />
                          </IconButton>
                        </>
                      )}
                    </div>

                    {topics.length > 0 && (
                      <div className={`kv-bot-collapse ${expandedTopics ? 'is-open' : ''}`}>
                        <div className="kv-bot-collapse-clip">
                          <div className="kv-bot-collapse-body ml-3.5 mt-0.5 border-l border-[var(--theme-surface-border)] pl-1.5">
                            <ConversationList
                              conversations={previewTopics}
                              reorder={topicReorderFor(bot.id)}
                              currentConversationId={currentConversationId}
                              generatingConversationIds={generatingConversationIds}
                              waitingConversations={waitingConversations}
                              titleGeneratingConversationIds={titleGeneratingConversationIds}
                              conversationRunMarks={conversationRunMarks}
                              scheduledTaskNamesByConversation={scheduledTaskNamesByConversation}
                              projects={EMPTY_PROJECTS}
                              sets={EMPTY_SETS}
                              lang={lang}
                              compact
                              showAssistantName={false}
                              onSelectConversation={(id, conversation) => {
                                onSelectConversation(id, conversation, { project: null, set: null })
                              }}
                              onOpenInPopout={onOpenInPopout}
                              onRenameConversation={onRenameConversation}
                              onRegenerateConversationTitle={(id) => onRegenerateConversationTitle(id)}
                              onTogglePinConversation={onTogglePinConversation}
                              onArchiveConversation={onArchiveConversation}
                              onExportConversation={onExportConversation}
                              onDeleteConversation={onDeleteConversation}
                              onMoveConversationToProject={NOOP_ASYNC}
                              onMoveConversationToSet={NOOP_ASYNC}
                            />
                            {topics.length > TOPIC_PREVIEW_LIMIT && (
                              <button
                                type="button"
                                onClick={() => {
                                  setShowAllTopicBotIds((prev) => {
                                    const next = new Set(prev)
                                    if (next.has(bot.id)) next.delete(bot.id)
                                    else next.add(bot.id)
                                    return next
                                  })
                                }}
                                className="ml-2 mt-0.5 rounded-md px-1.5 py-0.5 text-left text-[11.5px] font-medium text-[var(--text-muted)] transition-colors hover:bg-[var(--bg-hover)] hover:text-[var(--text)]"
                              >
                                {showAllTopics
                                  ? zh
                                    ? '收起'
                                    : 'Show less'
                                  : zh
                                    ? `展开全部 (${topics.length})`
                                    : `Show all (${topics.length})`}
                              </button>
                            )}
                          </div>
                        </div>
                      </div>
                    )}
                  </div>
                )
              })
            )}
            </div>
          </div>
        </div>
      </section>

      <NewBotModal
        open={newBotOpen}
        onClose={() => setNewBotOpen(false)}
        onCreated={handleBotCreated}
      />

      {menuState && menuBot && (
        <BotContextMenu
          bot={menuBot}
          anchor={menuState.anchor}
          lang={lang}
          onOpenHome={() => void openBotHome(menuBot)}
          onRename={() => startRenameBot(menuBot)}
          onNewTopic={() => void createBotTopic(menuBot)}
          onOpenDockTab={(tab) => void openBotDockSurface(menuBot, tab)}
          onTogglePause={() => void toggleBotPaused(menuBot)}
          onOpenFolder={() => void api.openLocalFile(menuBot.homePath).catch((err) => notifyError(botErrorMessage(err)))}
          onDelete={() => void deleteBot(menuBot)}
          onClose={() => setMenuState(null)}
        />
      )}
    </>
  )
})
