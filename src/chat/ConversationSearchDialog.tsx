import {
  Fragment,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type PointerEvent as ReactPointerEvent,
} from 'react'
import { createPortal } from 'react-dom'
import {
  ArrowUpRight,
  Clock,
  GitBranch,
  GitFork,
  Layers,
  Loader2,
  Pin,
  Search,
  Sparkles,
  X,
} from 'lucide-react'
import { api } from '../api/tauri'
import { isBotKickoffMessage, summarizeBotSystemTurnPreview, type BotSummary } from '../api/botContracts'
import { AgentIcon } from '../components/AgentIcon'
import { Button, IconButton } from '../components/Button'
import { notifyError } from '../components/appNoticeStore'
import { useT, type I18n } from '../components/i18n'
import { chatApi, normalizeAgentRuntime } from './api'
import { BotAvatar } from './bots/BotAvatar'
import { botErrorMessage } from './bots/botsStore'
import type { SidebarWaitKind } from './ConversationList'
import {
  displayConversationTitle,
  FORK_TITLE_SUFFIX,
  isPlaceholderTitle,
  isProvisionalTitle,
} from './conversationTitle'
import type { ConversationRunMark } from './hooks/useConversationRunMarks'
import { isMac } from './platform'
import { ProjectIcon } from './ProjectIcon'
import { HighlightText } from './searchHighlight'
import { dayBucket, dayBucketLabel, formatCompactAge, shortModelName } from './sessionLibrary/format'
import type { ConversationSelectionScope } from './Sidebar'
import { SwapTitle } from './SwapTitle'
import type { ChatProject, ChatSet, ConversationListItem, ConversationSearchHit, ConversationSearchScope } from './types'

const modKeyLabel = isMac ? '⌘' : 'Ctrl'
const EMPTY_QUERY_LIMIT = 24
const SEARCH_RESULT_LIMIT = 30
const NO_GENERATING_CONVERSATIONS: ReadonlySet<string> = new Set()

const EXTERNAL_AGENT_LABELS: Record<string, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
  gemini: 'Gemini CLI',
  kimi: 'Kimi CLI',
  pi: 'Pi',
  hermes: 'Hermes',
  grok: 'Grok',
  dsh: 'dsh',
  antigravity: 'Antigravity',
}

type SearchScopeId =
  | 'all'
  | 'active'
  | 'pinned'
  | 'projects'
  | 'bots'
  | 'sets'
  | `project:${string}`
  | `set:${string}`

interface ScopePill {
  id: SearchScopeId
  label: string
  count?: number
}

type SelectableSearchItem =
  | {
      kind: 'bot'
      key: string
      bot: BotSummary
      homeConversation?: ConversationListItem
    }
  | {
      kind: 'conversation'
      key: string
      conversation: ConversationSearchHit
    }

type SearchListEntry =
  | { kind: 'section'; key: string; label: string; count?: number }
  | SelectableSearchItem

type BackendSearchResult = {
  query: string
  scope?: ConversationSearchScope
  attempt: number
} & (
  | { status: 'success'; items: ConversationSearchHit[] }
  | { status: 'error' }
)

function conversationProjectId(conv: ConversationListItem): string | null {
  return conv.project_id ?? conv.projectId ?? null
}

function conversationSetId(conv: ConversationListItem): string | null {
  return conv.set_id ?? conv.setId ?? null
}

function conversationBotId(conv: ConversationListItem): string | null {
  return conv.bot_id ?? conv.botId ?? null
}

function findProject(conv: ConversationListItem, projects: readonly ChatProject[]): ChatProject | undefined {
  const pid = conversationProjectId(conv)
  if (pid) return projects.find((p) => p.id === pid)
  if (conv.folder) return projects.find((p) => p.name === conv.folder)
  return undefined
}

function findSet(conv: ConversationListItem, sets: readonly ChatSet[]): ChatSet | undefined {
  const sid = conversationSetId(conv)
  return sid ? sets.find((s) => s.id === sid) : undefined
}

function findBot(
  conv: ConversationListItem,
  bots: readonly BotSummary[],
  botByHomeId: ReadonlyMap<string, BotSummary>,
): BotSummary | undefined {
  const bid = conversationBotId(conv)
  if (bid) return bots.find((b) => b.id === bid)
  return botByHomeId.get(conv.id)
}

function splitQueryTokens(query: string): string[] {
  return query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
}

function matchesAllTokens(haystacks: Array<string | null | undefined>, tokens: readonly string[]): boolean {
  if (tokens.length === 0) return true
  const combined = haystacks
    .filter((v): v is string => Boolean(v && v.trim()))
    .join('\n')
    .toLowerCase()
  if (!combined) return false
  return tokens.every((tok) => combined.includes(tok))
}

function cleanPreviewText(rawPreview: string | undefined | null, visibleTitle: string): string {
  const raw = (rawPreview ?? '').trim()
  if (!raw || isBotKickoffMessage(raw)) return ''
  const botSummary = summarizeBotSystemTurnPreview(raw)
  const source = botSummary ?? raw
  const flat = source.replace(/\s+/g, ' ').trim()
  if (!flat || flat === visibleTitle || isPlaceholderTitle(flat)) return ''
  return flat
}

function waitingLabel(kind: SidebarWaitKind, t: I18n): string {
  if (kind === 'delegation') return t.chatWaitingSubtasks
  if (kind === 'approval') return t.chatWaitingApproval
  if (kind === 'consent') return t.chatWaitingConsent
  return t.chatWaitingInput
}

function matchBadgeLabel(hit: ConversationSearchHit, t: I18n): string | null {
  const field = hit.match_field ?? hit.matchField ?? ''
  const role = hit.match_role ?? hit.matchRole ?? ''
  switch (field) {
    case 'content':
      if (role === 'user') return t.chatSearchMatchUser
      if (role === 'assistant') return t.chatSearchMatchAssistant
      return t.chatSearchMatchContent
    case 'reasoning':
      return t.chatSearchMatchReasoning
    case 'preview':
      return t.chatSearchMatchPreview
    case 'model':
      return t.chatSearchMatchModel
    case 'assistant':
      return t.chatSearchMatchAssistantName
    case 'folder':
      return t.chatSearchMatchFolder
    default:
      return null
  }
}

function FooterKeyCap({ children }: { children: React.ReactNode }) {
  return (
    <kbd className="inline-flex h-[18px] min-w-[18px] items-center justify-center rounded-[4px] border border-border bg-muted/55 px-1 font-sans text-[10px] font-medium leading-none text-foreground/80">
      {children}
    </kbd>
  )
}

export interface ConversationSearchDialogProps {
  conversations: readonly ConversationListItem[]
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, SidebarWaitKind>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  scheduledTaskNamesByConversation?: ReadonlyMap<string, string[]>
  selectedProject?: ChatProject | null
  selectedSet?: ChatSet | null
  projects: readonly ChatProject[]
  sets: readonly ChatSet[]
  bots: readonly BotSummary[]
  onSelectConversation: (
    id: string,
    conversation?: ConversationSearchHit | ConversationListItem,
    scope?: ConversationSelectionScope,
  ) => void
  onOpenInPopout?: (conversationId: string) => void | Promise<void>
  onOpenSessionLibrary?: () => void
  onSidebarMutated?: () => void
  onClose: () => void
}

export function ConversationSearchDialog({
  conversations,
  currentConversationId,
  generatingConversationIds = NO_GENERATING_CONVERSATIONS,
  waitingConversations,
  conversationRunMarks,
  scheduledTaskNamesByConversation,
  selectedProject = null,
  selectedSet = null,
  projects,
  sets,
  bots,
  onSelectConversation,
  onOpenInPopout,
  onOpenSessionLibrary,
  onSidebarMutated,
  onClose,
}: ConversationSearchDialogProps) {
  const t = useT()
  const dialogRef = useRef<HTMLDialogElement>(null)
  const inputRef = useRef<HTMLInputElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const lastPointerPosRef = useRef<{ x: number; y: number } | null>(null)

  const [query, setQuery] = useState('')
  const [scope, setScope] = useState<SearchScopeId>('all')
  const [selectedKey, setSelectedKey] = useState<string>('')
  const [searchAttempt, setSearchAttempt] = useState(0)
  const [backendResult, setBackendResult] = useState<BackendSearchResult | null>(null)

  const normalizedQuery = query.trim()
  const queryTokens = useMemo(() => splitQueryTokens(query), [query])

  const botByHomeId = useMemo(() => {
    const map = new Map<string, BotSummary>()
    for (const bot of bots) {
      if (bot.homeConversationId) map.set(bot.homeConversationId, bot)
    }
    return map
  }, [bots])

  const isConversationActive = useCallback(
    (id: string) => Boolean(waitingConversations?.has(id) || generatingConversationIds.has(id)),
    [generatingConversationIds, waitingConversations],
  )

  const activeCount = useMemo(
    () => conversations.filter((c) => isConversationActive(c.id)).length,
    [conversations, isConversationActive],
  )

  const pinnedCount = useMemo(
    () => conversations.filter((c) => Boolean(c.pinned)).length,
    [conversations],
  )

  const scopePills = useMemo<ScopePill[]>(() => {
    const pills: ScopePill[] = [{ id: 'all', label: t.chatLibShelfAll }]
    if (selectedProject && projects.some((p) => p.id === selectedProject.id)) {
      pills.push({ id: `project:${selectedProject.id}`, label: selectedProject.name })
    } else if (selectedSet && sets.some((s) => s.id === selectedSet.id)) {
      pills.push({ id: `set:${selectedSet.id}`, label: `${t.chatSetPrefix} · ${selectedSet.name}` })
    }
    if (activeCount > 0) {
      pills.push({ id: 'active', label: t.chatSearchScopeActive, count: activeCount })
    }
    if (pinnedCount > 0) {
      pills.push({ id: 'pinned', label: t.chatPinnedGroup, count: pinnedCount })
    }
    if (projects.length > 0) {
      pills.push({ id: 'projects', label: t.chatTabProjects })
    }
    if (bots.length > 0) {
      pills.push({ id: 'bots', label: t.chatSearchScopeBots, count: bots.length })
    }
    if (sets.length > 0) {
      pills.push({ id: 'sets', label: t.chatTabSets })
    }
    return pills
  }, [activeCount, bots.length, pinnedCount, projects, selectedProject, selectedSet, sets, t])

  useEffect(() => {
    if (!scopePills.some((pill) => pill.id === scope)) {
      setScope('all')
    }
  }, [scope, scopePills])

  useEffect(() => {
    const previousFocus = document.activeElement
    const dialog = dialogRef.current
    if (dialog && !dialog.open) dialog.showModal?.()
    inputRef.current?.focus()
    return () => {
      if (dialog?.open) dialog.close()
      if (previousFocus instanceof HTMLElement && previousFocus.isConnected) previousFocus.focus()
    }
  }, [])

  const backendScope = useMemo((): ConversationSearchScope | undefined => {
    if (scope === 'all') return undefined
    if (scope === 'active') {
      return { kind: 'ids', ids: [...new Set([...generatingConversationIds, ...(waitingConversations?.keys() ?? [])])] }
    }
    if (scope === 'pinned') return { kind: 'pinned' }
    if (scope === 'bots') return { kind: 'bots', home_ids: [...botByHomeId.keys()] }
    if (scope === 'projects') return { kind: 'projects', project_ids: projects.map(project => project.id) }
    if (scope === 'sets') return { kind: 'sets', ids: sets.map(set => set.id) }
    if (scope.startsWith('set:')) return { kind: 'sets', ids: [scope.slice('set:'.length)] }
    const project = projects.find(project => project.id === scope.slice('project:'.length))
    if (project) return { kind: 'project', id: project.id, name: project.name }
    return { kind: 'ids', ids: [] }
  }, [botByHomeId, generatingConversationIds, projects, scope, sets, waitingConversations])

  useEffect(() => {
    setBackendResult(null)
    if (!normalizedQuery) return
    let cancelled = false
    const request = { query: normalizedQuery, scope: backendScope, attempt: searchAttempt }
    const timer = window.setTimeout(() => {
      void chatApi
        .searchConversations(request.query, SEARCH_RESULT_LIMIT, request.scope)
        .then((items) => {
          if (!cancelled) setBackendResult({ ...request, status: 'success', items })
        })
        .catch(() => {
          if (!cancelled) setBackendResult({ ...request, status: 'error' })
        })
    }, 160)
    return () => {
      cancelled = true
      window.clearTimeout(timer)
    }
  }, [backendScope, normalizedQuery, searchAttempt])

  const currentBackendResult = backendResult?.query === normalizedQuery
    && backendResult.scope === backendScope
    && backendResult.attempt === searchAttempt
    ? backendResult
    : null
  const searching = Boolean(normalizedQuery && !currentBackendResult)
  const searchFailed = currentBackendResult?.status === 'error'

  const conversationMatchesScope = useCallback(
    (conv: ConversationListItem): boolean => {
      if (scope === 'all') return true
      if (scope === 'active') return isConversationActive(conv.id)
      if (scope === 'pinned') return Boolean(conv.pinned)
      const ownerBot = findBot(conv, bots, botByHomeId)
      if (scope === 'bots') return Boolean(ownerBot)
      if (scope === 'projects') {
        return !ownerBot && Boolean(findProject(conv, projects) || conv.folder)
      }
      if (scope === 'sets') {
        return !ownerBot && Boolean(findSet(conv, sets))
      }
      if (scope.startsWith('project:')) {
        const targetId = scope.slice('project:'.length)
        const target = projects.find((p) => p.id === targetId)
        if (!target || ownerBot) return false
        const pid = conversationProjectId(conv)
        return pid ? pid === target.id : conv.folder === target.name
      }
      if (scope.startsWith('set:')) {
        const targetId = scope.slice('set:'.length)
        return !ownerBot && conversationSetId(conv) === targetId
      }
      return true
    },
    [botByHomeId, bots, isConversationActive, projects, scope, sets],
  )

  const conversationMatchesLocalQuery = useCallback(
    (conv: ConversationListItem): ConversationSearchHit | null => {
      if (queryTokens.length === 0) return conv
      const project = findProject(conv, projects)
      const set = findSet(conv, sets)
      const bot = findBot(conv, bots, botByHomeId)
      const visibleTitle = displayConversationTitle(conv.title, conv.preview)
      const fullTitle = isPlaceholderTitle(conv.title) ? '' : conv.title ?? ''
      const preview = conv.preview ?? ''
      const folder = conv.folder ?? ''
      const projectPath = project ? project.root_path ?? project.rootPath ?? '' : ''
      const assistant = conv.assistant_name ?? conv.assistantName ?? ''
      const branch = conv.worktree?.branch ?? ''
      const matched = matchesAllTokens(
        [
          visibleTitle,
          fullTitle,
          preview,
          folder,
          project?.name,
          projectPath,
          set?.name,
          bot?.name,
          assistant,
          conv.model,
          branch,
        ],
        queryTokens,
      )
      if (!matched) return null

      const lowerNeedle = normalizedQuery.toLowerCase()
      const titleHit = matchesAllTokens([visibleTitle, fullTitle], queryTokens)
      if (titleHit) {
        return { ...conv, match_field: 'title' }
      }
      if (preview && matchesAllTokens([preview], queryTokens)) {
        return {
          ...conv,
          match_field: 'preview',
          match_snippet: cleanPreviewText(preview, visibleTitle) || preview,
        }
      }
      if (assistant && assistant.toLowerCase().includes(lowerNeedle)) {
        return { ...conv, match_field: 'assistant', match_snippet: assistant }
      }
      if (conv.model && conv.model.toLowerCase().includes(lowerNeedle)) {
        return { ...conv, match_field: 'model', match_snippet: conv.model }
      }
      return {
        ...conv,
        match_field: 'folder',
        match_snippet: project?.name ?? set?.name ?? bot?.name ?? folder,
      }
    },
    [botByHomeId, bots, normalizedQuery, projects, queryTokens, sets],
  )

  const matchingBots = useMemo<SelectableSearchItem[]>(() => {
    if (bots.length === 0) return []
    if (scope !== 'all' && scope !== 'bots') return []
    if (!normalizedQuery && scope !== 'bots') return []

    const convById = new Map(conversations.map((c) => [c.id, c]))
    const filtered = bots.filter((bot) => {
      if (!normalizedQuery) return true
      return matchesAllTokens([bot.name, bot.slug, bot.soulSummary], queryTokens)
    })
    // Surface bots waiting on user or actively working first, then manual sort order.
    filtered.sort((a, b) => {
      const aAttention = (a.needsYouCount > 0 ? 2 : 0) + (a.workingCount > 0 ? 1 : 0)
      const bAttention = (b.needsYouCount > 0 ? 2 : 0) + (b.workingCount > 0 ? 1 : 0)
      if (bAttention !== aAttention) return bAttention - aAttention
      return a.sortOrder - b.sortOrder
    })
    const cap = scope === 'bots' && !normalizedQuery ? 8 : 4
    return filtered.slice(0, cap).map((bot) => ({
      kind: 'bot' as const,
      key: `bot:${bot.id}`,
      bot,
      homeConversation: bot.homeConversationId ? convById.get(bot.homeConversationId) : undefined,
    }))
  }, [bots, conversations, normalizedQuery, queryTokens, scope])

  const mergedConversations = useMemo<ConversationSearchHit[]>(() => {
    const localById = new Map(conversations.map((c) => [c.id, c]))
    if (!normalizedQuery) {
      return conversations.filter(conversationMatchesScope)
    }

    const combined = new Map<string, ConversationSearchHit>()
    const freshBackendItems = currentBackendResult?.status === 'success' ? currentBackendResult.items : []

    for (const hit of freshBackendItems) {
      const overlaid = localById.get(hit.id)
      const merged: ConversationSearchHit = overlaid
        ? {
            ...hit,
            ...overlaid,
            match_field: hit.match_field ?? hit.matchField,
            match_role: hit.match_role ?? hit.matchRole,
            match_message_id: hit.match_message_id ?? hit.matchMessageId,
            match_snippet: hit.match_snippet ?? hit.matchSnippet,
          }
        : hit
      if (conversationMatchesScope(merged)) {
        combined.set(merged.id, merged)
      }
    }

    for (const conv of conversations) {
      if (combined.has(conv.id) || !conversationMatchesScope(conv)) continue
      const localHit = conversationMatchesLocalQuery(conv)
      if (localHit) {
        combined.set(conv.id, localHit)
      }
    }

    return Array.from(combined.values())
      .sort((a, b) => (b.updated_at ?? 0) - (a.updated_at ?? 0))
      .slice(0, SEARCH_RESULT_LIMIT)
  }, [
    conversationMatchesLocalQuery,
    conversationMatchesScope,
    conversations,
    currentBackendResult,
    normalizedQuery,
  ])

  const { entries, selectableItems } = useMemo(() => {
    const outEntries: SearchListEntry[] = []
    const outSelectable: SelectableSearchItem[] = []
    const nowSec = Math.floor(Date.now() / 1000)

    if (matchingBots.length > 0) {
      outEntries.push({
        kind: 'section',
        key: 'sec:bots',
        label: t.chatSearchScopeBots,
        count: matchingBots.length,
      })
      for (const item of matchingBots) {
        outEntries.push(item)
        outSelectable.push(item)
      }
    }

    if (normalizedQuery) {
      if (mergedConversations.length > 0) {
        outEntries.push({
          kind: 'section',
          key: 'sec:results',
          label: t.chatSearchResults,
          count: mergedConversations.length,
        })
        for (const conv of mergedConversations) {
          const item: SelectableSearchItem = {
            kind: 'conversation',
            key: `conv:${conv.id}`,
            conversation: conv,
          }
          outEntries.push(item)
          outSelectable.push(item)
        }
      }
      return { entries: outEntries, selectableItems: outSelectable }
    }

    // Empty query: hide Bot Home chats that are already listed in the Bots section above.
    const listedBotHomeIds = new Set(
      matchingBots
        .map((m) => (m.kind === 'bot' ? m.bot.homeConversationId : null))
        .filter((id): id is string => Boolean(id)),
    )
    const pool = mergedConversations.filter((c) => !listedBotHomeIds.has(c.id))
    let remaining = EMPTY_QUERY_LIMIT
    const pushGroup = (key: string, label: string, items: ConversationSearchHit[]) => {
      const visible = items.slice(0, remaining)
      if (visible.length === 0) return
      remaining -= visible.length
      outEntries.push({ kind: 'section', key, label, count: visible.length })
      for (const conv of visible) {
        const selectable: SelectableSearchItem = {
          kind: 'conversation',
          key: `conv:${conv.id}`,
          conversation: conv,
        }
        outEntries.push(selectable)
        outSelectable.push(selectable)
      }
    }

    if (scope === 'pinned' || scope === 'active') {
      const label = scope === 'active' ? t.chatSearchGroupActive : t.chatPinnedGroup
      pushGroup(`sec:${scope}`, label, pool)
      return { entries: outEntries, selectableItems: outSelectable }
    }

    const activeItems: ConversationSearchHit[] = []
    const pinnedItems: ConversationSearchHit[] = []
    const byBucket = new Map<ReturnType<typeof dayBucket>, ConversationSearchHit[]>()

    for (const conv of pool) {
      if (isConversationActive(conv.id)) {
        activeItems.push(conv)
      } else if (conv.pinned) {
        pinnedItems.push(conv)
      } else {
        const bucket = dayBucket(conv.updated_at || conv.created_at || 0, nowSec)
        const list = byBucket.get(bucket)
        if (list) list.push(conv)
        else byBucket.set(bucket, [conv])
      }
    }

    pushGroup('sec:active', t.chatSearchGroupActive, activeItems)
    pushGroup('sec:pinned', t.chatPinnedGroup, pinnedItems)
    for (const bucket of ['today', 'yesterday', 'week', 'older'] as const) {
      pushGroup(`sec:${bucket}`, dayBucketLabel(bucket, t), byBucket.get(bucket) ?? [])
    }

    return { entries: outEntries, selectableItems: outSelectable }
  }, [isConversationActive, matchingBots, mergedConversations, normalizedQuery, scope, t])

  const activeIndex = useMemo(() => {
    if (selectableItems.length === 0) return -1
    const found = selectableItems.findIndex((item) => item.key === selectedKey)
    return found >= 0 ? found : 0
  }, [selectableItems, selectedKey])

  const activeItem = activeIndex >= 0 ? selectableItems[activeIndex] : undefined

  const revealKeyInList = useCallback((key: string) => {
    window.requestAnimationFrame(() => {
      const container = listRef.current
      if (!container) return
      const target = container.querySelector<HTMLElement>(`[data-search-key="${CSS.escape(key)}"]`)
      target?.scrollIntoView?.({ block: 'nearest' })
    })
  }, [])

  const selectConversationItem = useCallback(
    (conversation: ConversationSearchHit, inPopout = false) => {
      if (inPopout && onOpenInPopout) {
        void onOpenInPopout(conversation.id)
        onClose()
        return
      }
      const ownerBot = findBot(conversation, bots, botByHomeId)
      const ownerSet = ownerBot ? undefined : findSet(conversation, sets)
      const ownerProject = ownerBot || ownerSet ? undefined : findProject(conversation, projects)
      onSelectConversation(conversation.id, conversation, {
        project: ownerProject ?? null,
        set: ownerSet ?? null,
      })
      onClose()
    },
    [botByHomeId, bots, onClose, onOpenInPopout, onSelectConversation, projects, sets],
  )

  const activateBotItem = useCallback(
    async (bot: BotSummary, homeConversation?: ConversationListItem) => {
      try {
        if (bot.homeConversationId) {
          onSelectConversation(bot.homeConversationId, homeConversation, { project: null, set: null })
          onClose()
          return
        }
        const { conversation } = await api.botsOpenHomeChat(bot.id)
        onSidebarMutated?.()
        onSelectConversation(conversation.id, undefined, { project: null, set: null })
        onClose()
      } catch (err) {
        void notifyError(botErrorMessage(err))
      }
    },
    [onClose, onSelectConversation, onSidebarMutated],
  )

  const activateItem = useCallback(
    (item: SelectableSearchItem | undefined, inPopout = false) => {
      if (!item) return
      if (item.kind === 'conversation') {
        selectConversationItem(item.conversation, inPopout)
      } else {
        void activateBotItem(item.bot, item.homeConversation)
      }
    },
    [activateBotItem, selectConversationItem],
  )

  const cycleScope = useCallback(
    (direction: 1 | -1) => {
      if (scopePills.length <= 1) return
      const currentIdx = scopePills.findIndex((p) => p.id === scope)
      const nextIdx =
        currentIdx < 0
          ? 0
          : (currentIdx + direction + scopePills.length) % scopePills.length
      setScope(scopePills[nextIdx].id)
      setSelectedKey('')
      inputRef.current?.focus()
    },
    [scope, scopePills],
  )

  const handleDialogKeyDown = (event: ReactKeyboardEvent<HTMLDialogElement>) => {
    const key = event.key.toLowerCase()
    const overlapsGlobalShortcut = (event.ctrlKey || event.metaKey) && (key === 'n' || key === 'p')
    if (overlapsGlobalShortcut || key === 'escape') event.stopPropagation()
    if (event.nativeEvent.isComposing || event.keyCode === 229) {
      if (key === 'escape') event.preventDefault()
      return
    }

    if (key === 'escape') {
      event.preventDefault()
      onClose()
      return
    }
    if (overlapsGlobalShortcut) event.preventDefault()

    if (key === 'tab' && !event.ctrlKey && !event.metaKey && !event.altKey) {
      const controls = Array.from(event.currentTarget.querySelectorAll<HTMLElement>(
        ':is(input, button):not(:disabled):not([tabindex="-1"])',
      ))
      const index = controls.findIndex(control => control === event.target)
      const direction = event.shiftKey ? -1 : 1
      event.preventDefault()
      controls[(index + direction + controls.length) % controls.length]?.focus()
      return
    }

    const mod = isMac ? event.metaKey : event.ctrlKey
    if (mod && !event.altKey && !event.shiftKey && /^[1-9]$/.test(event.key)) {
      const digitIndex = Number(event.key) - 1
      const target = selectableItems[digitIndex]
      if (target) {
        event.preventDefault()
        activateItem(target, false)
      }
      return
    }

    if (event.target !== inputRef.current) return
    const down = key === 'arrowdown'
    const up = key === 'arrowup'
    if (event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey && (down || up)) {
      if (scopePills.length > 1) {
        event.preventDefault()
        cycleScope(down ? 1 : -1)
      }
      return
    }

    const emacsNavigation = event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey
    const plainArrow = !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey
    const next = (plainArrow && down) || (emacsNavigation && key === 'n')
    const previous = (plainArrow && up) || (emacsNavigation && key === 'p')
    if ((next || previous) && activeIndex >= 0) {
      event.preventDefault()
      const direction = next ? 1 : -1
      const count = selectableItems.length
      const nextItem = selectableItems[(activeIndex + direction + count) % count]
      setSelectedKey(nextItem.key)
      revealKeyInList(nextItem.key)
      return
    }

    if (event.key === 'Enter' && activeItem) {
      event.preventDefault()
      activateItem(activeItem, mod)
    }
  }

  const handleListPointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const prev = lastPointerPosRef.current
    if (prev && prev.x === event.clientX && prev.y === event.clientY) return
    lastPointerPosRef.current = { x: event.clientX, y: event.clientY }
    const row = (event.target as HTMLElement | null)?.closest<HTMLElement>('[data-search-key]')
    const key = row?.dataset.searchKey
    if (key && key !== selectedKey) {
      setSelectedKey(key)
    }
  }

  const activeScopePill = scopePills.find((p) => p.id === scope)
  const placeholder =
    scope === 'bots'
      ? t.chatSearchPlaceholderBots
      : scope !== 'all' && activeScopePill
        ? t.chatSearchPlaceholderScoped.replace('{scope}', activeScopePill.label)
        : t.chatSearchPlaceholderAll

  const shortcutIndexByKey = useMemo(() => {
    const map = new Map<string, number>()
    selectableItems.slice(0, 9).forEach((item, index) => {
      map.set(item.key, index)
    })
    return map
  }, [selectableItems])

  const nowSec = Math.floor(Date.now() / 1000)

  return createPortal(
    <dialog
      ref={dialogRef}
      className="kv-modal kv-search-dialog"
      aria-label={t.chatSearchConversations}
      data-tauri-drag-region="false"
      onCancel={event => {
        event.preventDefault()
        onClose()
      }}
      onMouseDown={event => {
        event.stopPropagation()
        if (event.target === event.currentTarget) onClose()
      }}
      onKeyDown={handleDialogKeyDown}
    >
        {/* Top Search Input Row */}
        <div className="flex shrink-0 items-center gap-2.5 border-b border-border/80 px-3.5 py-2.5">
          <span className="flex h-5 w-5 shrink-0 items-center justify-center text-muted-foreground">
            {searching ? (
              <Loader2 size={16} strokeWidth={1.9} className="animate-spin" aria-hidden="true" />
            ) : (
              <Search size={16} strokeWidth={1.9} aria-hidden="true" />
            )}
          </span>
          <input
            ref={inputRef}
            type="text"
            role="combobox"
            aria-expanded="true"
            aria-controls="kv-conversation-search-listbox"
            aria-activedescendant={activeItem ? `kv-search-opt-${activeItem.key}` : undefined}
            aria-label={t.chatSearchConversations}
            aria-keyshortcuts={scopePills.length > 1 ? 'Alt+ArrowDown Alt+ArrowUp' : undefined}
            value={query}
            autoCapitalize="off"
            autoCorrect="off"
            autoComplete="off"
            spellCheck={false}
            placeholder={placeholder}
            onChange={(event) => {
              const next = event.target.value
              if (next === '@' && query === '' && scope === 'all' && bots.length > 0) {
                setScope('bots')
                setSelectedKey('')
                return
              }
              setQuery(next)
              setSelectedKey('')
            }}
            onKeyDown={(event) => {
              if (event.key === 'Backspace' && query === '' && scope !== 'all') {
                event.preventDefault()
                setScope('all')
                setSelectedKey('')
              }
            }}
            className="min-w-0 flex-1 bg-transparent text-[14.5px] font-medium text-foreground outline-none placeholder:font-normal placeholder:text-muted-foreground"
          />
          {query && (
            <div className="shrink-0">
              <IconButton
                size="xs"
                variant="ghost"
                label={t.dialogClear}
                onClick={() => {
                  setQuery('')
                  setSelectedKey('')
                  inputRef.current?.focus()
                }}
              >
                <X size={14} />
              </IconButton>
            </div>
          )}
        </div>

        {/* Scope Filter Bar */}
        {scopePills.length > 1 && (
          <div
            className="custom-scrollbar flex shrink-0 items-center gap-1 overflow-x-auto border-b border-border/60 bg-muted/30 px-3 py-1.5"
            role="group"
            aria-label={t.chatLibScope}
          >
            {scopePills.map((pill) => {
              const selected = scope === pill.id
              return (
                <button
                  key={pill.id}
                  type="button"
                  aria-pressed={selected}
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={() => {
                    setScope(selected && pill.id !== 'all' ? 'all' : pill.id)
                    setSelectedKey('')
                    inputRef.current?.focus()
                  }}
                  className={`inline-flex h-6 shrink-0 items-center gap-1.5 rounded-md border px-2 text-[11.5px] font-medium transition-colors focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring ${
                    selected
                      ? 'border-border bg-background text-foreground shadow-2xs'
                      : 'border-transparent text-muted-foreground hover:bg-foreground/[0.04] hover:text-foreground'
                  }`}
                >
                  {pill.id === 'active' && (
                    <span className="h-1.5 w-1.5 rounded-full bg-accent" aria-hidden="true" />
                  )}
                  {pill.id === 'pinned' && <Pin size={10.5} strokeWidth={2} aria-hidden="true" />}
                  {pill.id.startsWith('project:') && selectedProject && (
                    <ProjectIcon
                      workdir={selectedProject.root_path ?? selectedProject.rootPath}
                      color={selectedProject.color}
                      name={selectedProject.name}
                    />
                  )}
                  {pill.id.startsWith('set:') && (
                    <Layers
                      size={11}
                      style={selectedSet?.color ? { color: selectedSet.color } : undefined}
                      aria-hidden="true"
                    />
                  )}
                  <span className="max-w-[140px] truncate">{pill.label}</span>
                  {pill.count !== undefined && pill.count > 0 && (
                    <span
                      className={`rounded-full px-1 text-[10px] tabular-nums leading-4 ${
                        selected ? 'bg-muted text-foreground' : 'bg-foreground/[0.05] text-muted-foreground'
                      }`}
                    >
                      {pill.count}
                    </span>
                  )}
                </button>
              )
            })}
          </div>
        )}

        {searchFailed && (
          <div className="flex shrink-0 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-b border-border/60 px-3.5 py-1.5">
            <p role="alert" className="text-[12px] text-danger">{t.chatSearchFullTextFailed}</p>
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                inputRef.current?.focus()
                setSearchAttempt(attempt => attempt + 1)
              }}
            >
              {t.chatRetry}
            </Button>
          </div>
        )}

        {/* Result List */}
        <div
          id="kv-conversation-search-listbox"
          ref={listRef}
          role="listbox"
          aria-label={t.chatSearchConversations}
          onPointerMove={handleListPointerMove}
          className="custom-scrollbar min-h-0 flex-1 overflow-y-auto px-2 py-2"
        >
          {selectableItems.length > 0 ? (
            entries.map((entry) => {
              if (entry.kind === 'section') {
                return (
                  <div
                    key={entry.key}
                    role="presentation"
                    className="mt-2 mb-1 flex items-center justify-between px-2.5 first:mt-0.5"
                  >
                    <span className="text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                      {entry.label}
                    </span>
                    {entry.count !== undefined && (
                      <span className="text-[10.5px] tabular-nums text-muted-foreground/75">
                        {entry.count}
                      </span>
                    )}
                  </div>
                )
              }

              const isSelected = activeItem?.key === entry.key
              const shortcutIdx = shortcutIndexByKey.get(entry.key)

              if (entry.kind === 'bot') {
                const { bot, homeConversation } = entry
                const isHomeCurrent =
                  Boolean(bot.homeConversationId) && bot.homeConversationId === currentConversationId
                const ageSec = homeConversation?.updated_at || Math.floor((bot.updatedAt || 0) / 1000)
                const ageLabel = ageSec > 0 ? formatCompactAge(ageSec, nowSec) : ''
                const summary = (bot.soulSummary ?? '').replace(/\s+/g, ' ').trim()

                return (
                  <div
                    key={entry.key}
                    id={`kv-search-opt-${entry.key}`}
                    role="option"
                    aria-selected={isSelected}
                    data-search-key={entry.key}
                    onClick={() => activateItem(entry, false)}
                    className={`group flex cursor-pointer items-center gap-2.5 rounded-lg border px-2.5 py-2 text-left transition-colors ${
                      isSelected
                        ? 'border-border bg-muted/70 text-foreground'
                        : 'border-transparent hover:bg-foreground/[0.035]'
                    }`}
                  >
                    <span className="relative flex h-6 w-6 shrink-0 items-center justify-center self-start pt-0.5">
                      <BotAvatar avatar={bot.avatar} color={bot.color} size={20} paused={bot.paused} />
                      {!bot.paused && (bot.needsYouCount > 0 || bot.workingCount > 0) && (
                        <span
                          className={`absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full ring-2 ring-background ${
                            bot.needsYouCount > 0 ? 'bg-warning' : 'bg-accent'
                          }`}
                          aria-hidden="true"
                        />
                      )}
                    </span>

                    <div className="min-w-0 flex-1">
                      <div className="flex min-w-0 items-center gap-1.5">
                        <HighlightText
                          text={bot.name}
                          query={normalizedQuery}
                          className="min-w-0 truncate text-[13.5px] font-semibold text-foreground"
                        />
                        {ageLabel && (
                          <span className="shrink-0 text-[11px] tabular-nums text-muted-foreground">
                            {ageLabel}
                          </span>
                        )}
                        <span className="shrink-0 rounded border border-border/80 bg-background/75 px-1.5 py-px text-[10px] font-medium text-muted-foreground">
                          {t.chatSearchBotHomeBadge}
                        </span>
                        {bot.paused && (
                          <span className="shrink-0 rounded border border-border/80 bg-muted px-1.5 py-px text-[10px] font-medium text-muted-foreground">
                            {t.chatSearchBotPausedBadge}
                          </span>
                        )}
                        {isHomeCurrent && (
                          <span className="shrink-0 rounded border border-border/80 bg-accent-soft px-1.5 py-px text-[10px] font-medium text-accent">
                            {t.chatSearchCurrentBadge}
                          </span>
                        )}
                      </div>
                      {summary && (
                        <p className="mt-0.5 line-clamp-1 text-[12px] leading-snug text-muted-foreground">
                          {normalizedQuery ? (
                            <HighlightText text={summary} query={normalizedQuery} />
                          ) : (
                            summary
                          )}
                        </p>
                      )}
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      {bot.needsYouCount > 0 && (
                        <span className="rounded-md bg-warning/15 px-1.5 py-0.5 text-[10.5px] font-semibold tabular-nums text-warning">
                          {t.chatSearchBotNeedsYou.replace('{n}', String(bot.needsYouCount))}
                        </span>
                      )}
                      {shortcutIdx !== undefined && (
                        <span className="hidden items-center gap-0.5 sm:inline-flex">
                          <FooterKeyCap>{`${modKeyLabel}${shortcutIdx + 1}`}</FooterKeyCap>
                        </span>
                      )}
                    </div>
                  </div>
                )
              }

              // Conversation Row
              const conv = entry.conversation
              const isCurrent = conv.id === currentConversationId
              const waitKind = waitingConversations?.get(conv.id)
              const waitText = waitKind ? waitingLabel(waitKind, t) : ''
              const isWaiting = Boolean(waitKind)
              const isGenerating = !isWaiting && generatingConversationIds.has(conv.id)
              const runMark =
                isWaiting || isGenerating
                  ? undefined
                  : conversationRunMarks?.get(conv.id)
                    ?? (conv.triage?.unread && !isCurrent ? 'unread' : undefined)

              const isFork = Boolean(conv.forked_from ?? conv.forkedFrom)
              const rawListedTitle = displayConversationTitle(conv.title, conv.preview)
              const strippedTitle =
                isFork && rawListedTitle.endsWith(FORK_TITLE_SUFFIX)
                  ? rawListedTitle.slice(0, -FORK_TITLE_SUFFIX.length)
                  : rawListedTitle
              const visibleTitle = strippedTitle || t.chatLibUntitled

              const ownerBot = findBot(conv, bots, botByHomeId)
              const ownerSet = ownerBot ? undefined : findSet(conv, sets)
              const ownerProject = ownerBot || ownerSet ? undefined : findProject(conv, projects)
              const projectLabel = ownerProject?.name ?? (!ownerBot && !ownerSet ? conv.folder ?? '' : '')
              const worktreeBranch = conv.worktree?.branch?.trim() || ''

              const runtime = normalizeAgentRuntime(conv)
              const externalAgentId = runtime.kind === 'external' ? runtime.externalAgentId || null : null
              const runtimeLabel = externalAgentId
                ? EXTERNAL_AGENT_LABELS[externalAgentId] ?? externalAgentId
                : shortModelName(conv.model)
              const hasSchedule = Boolean(scheduledTaskNamesByConversation?.get(conv.id)?.length)

              const updatedAt = conv.updated_at || conv.created_at || 0
              const ageLabel = updatedAt > 0 ? formatCompactAge(updatedAt, nowSec) : ''

              const rawSnippet = (conv.match_snippet ?? conv.matchSnippet ?? '').trim()
              const matchField = conv.match_field ?? conv.matchField ?? ''
              const badgeText = normalizedQuery ? matchBadgeLabel(conv, t) : null
              const cleanSnippet = rawSnippet
                ? cleanPreviewText(rawSnippet, visibleTitle) || (rawSnippet !== visibleTitle ? rawSnippet : '')
                : ''
              const fallbackPreview = cleanPreviewText(conv.preview, visibleTitle)

              const supportingLine = normalizedQuery
                ? matchField && matchField !== 'title' && matchField !== 'folder' && cleanSnippet
                  ? cleanSnippet
                  : fallbackPreview
                : fallbackPreview

              const statusPipTone = isWaiting
                ? 'bg-warning'
                : isGenerating
                  ? 'bg-accent animate-pulse'
                  : runMark === 'failed'
                    ? 'bg-danger'
                    : runMark === 'unread'
                      ? 'bg-accent'
                      : null

              return (
                <div
                  key={entry.key}
                  id={`kv-search-opt-${entry.key}`}
                  role="option"
                  aria-selected={isSelected}
                  data-search-key={entry.key}
                  onClick={(event) => {
                    const mod = isMac ? event.metaKey : event.ctrlKey
                    activateItem(entry, mod)
                  }}
                  className={`group flex cursor-pointer items-start gap-2.5 rounded-lg border px-2.5 py-2 text-left transition-colors ${
                    isSelected
                      ? 'border-border bg-muted/70 text-foreground'
                      : isCurrent
                        ? 'border-transparent bg-foreground/[0.03]'
                        : 'border-transparent hover:bg-foreground/[0.035]'
                  }`}
                >
                  {/* Leading Runtime / Bot Identity + Live Status Dot */}
                  <span className="relative mt-0.5 flex h-5 w-5 shrink-0 items-center justify-center">
                    {ownerBot ? (
                      <BotAvatar
                        avatar={ownerBot.avatar}
                        color={ownerBot.color}
                        size={18}
                        paused={ownerBot.paused}
                      />
                    ) : externalAgentId ? (
                      <AgentIcon id={externalAgentId} size={16} />
                    ) : (
                      <AgentIcon id="kivio" size={16} />
                    )}
                    {statusPipTone && (
                      <span
                        className={`pointer-events-none absolute -right-0.5 -bottom-0.5 h-2 w-2 rounded-full ring-2 ring-background ${statusPipTone}`}
                        aria-hidden="true"
                      />
                    )}
                  </span>

                  {/* Center Primary + Supporting Content */}
                  <div className="min-w-0 flex-1">
                    <div className="flex min-w-0 items-center justify-between gap-2">
                      <div className="flex min-w-0 flex-1 items-center gap-1.5">
                        {normalizedQuery ? (
                          <HighlightText
                            text={visibleTitle}
                            query={normalizedQuery}
                            className={`min-w-0 truncate text-[13.5px] font-medium text-foreground${
                              isGenerating && isProvisionalTitle(strippedTitle, conv.preview)
                                ? ' kv-title-provisional'
                                : ''
                            }`}
                          />
                        ) : (
                          <SwapTitle
                            text={visibleTitle}
                            title={visibleTitle}
                            className={`min-w-0 truncate text-[13.5px] font-medium text-foreground${
                              isGenerating && isProvisionalTitle(strippedTitle, conv.preview)
                                ? ' kv-title-provisional'
                                : ''
                            }`}
                          />
                        )}

                        {isFork && (
                          <GitFork
                            size={11.5}
                            strokeWidth={1.9}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden="true"
                          />
                        )}
                        {conv.pinned && (
                          <Pin
                            size={11}
                            strokeWidth={2}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden="true"
                          />
                        )}
                        {hasSchedule && (
                          <Clock
                            size={11}
                            strokeWidth={1.9}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden="true"
                          />
                        )}
                        {ageLabel && (
                          <span className="shrink-0 text-[11px] tabular-nums text-muted-foreground">
                            {ageLabel}
                          </span>
                        )}
                        {isCurrent && (
                          <span className="shrink-0 rounded border border-border/80 bg-background/80 px-1.5 py-px text-[10px] font-medium text-muted-foreground">
                            {t.chatSearchCurrentBadge}
                          </span>
                        )}
                        {(waitText || isGenerating) && (
                          <span
                            className={`shrink-0 rounded px-1.5 py-px text-[10px] font-medium ${
                              isWaiting
                                ? 'bg-warning/15 text-warning'
                                : 'bg-accent-soft text-accent'
                            }`}
                          >
                            {waitText || t.chatGenerating}
                          </span>
                        )}
                      </div>

                      {/* Trailing Owner Location Chip + Digit Shortcut */}
                      <div className="flex max-w-[44%] shrink-0 items-center justify-end gap-1.5">
                        {ownerBot && (
                          <span className="inline-flex max-w-[165px] items-center gap-1 rounded-md border border-border/75 bg-muted/60 px-1.5 py-0.5 text-[11px] font-medium leading-none text-foreground/85">
                            <span className="truncate">
                              <HighlightText text={ownerBot.name} query={normalizedQuery} />
                            </span>
                          </span>
                        )}
                        {!ownerBot && ownerSet && (
                          <span className="inline-flex max-w-[165px] items-center gap-1 rounded-md border border-border/75 bg-muted/60 px-1.5 py-0.5 text-[11px] font-medium leading-none text-foreground/85">
                            <Layers
                              size={11}
                              className="shrink-0"
                              style={ownerSet.color ? { color: ownerSet.color } : undefined}
                              aria-hidden="true"
                            />
                            <span className="truncate">
                              <HighlightText text={ownerSet.name} query={normalizedQuery} />
                            </span>
                          </span>
                        )}
                        {!ownerBot && !ownerSet && (projectLabel || worktreeBranch) && (
                          <span className="inline-flex max-w-[200px] items-center gap-1 overflow-hidden rounded-md border border-border/75 bg-muted/60 px-1.5 py-0.5 text-[11px] font-medium leading-none text-foreground/85">
                            {projectLabel && (
                              <>
                                <ProjectIcon
                                  workdir={
                                    ownerProject
                                      ? ownerProject.root_path ?? ownerProject.rootPath
                                      : undefined
                                  }
                                  color={ownerProject?.color}
                                  name={projectLabel}
                                />
                                <span
                                  className={`min-w-0 truncate ${
                                    worktreeBranch ? 'max-w-[105px]' : ''
                                  }`}
                                >
                                  <HighlightText text={projectLabel} query={normalizedQuery} />
                                </span>
                              </>
                            )}
                            {projectLabel && worktreeBranch && (
                              <span className="shrink-0 text-muted-foreground/60" aria-hidden="true">
                                ·
                              </span>
                            )}
                            {worktreeBranch && (
                              <span className="inline-flex min-w-0 items-center gap-0.5 truncate text-muted-foreground">
                                <GitBranch size={10} className="shrink-0" aria-hidden="true" />
                                <span className="truncate">{worktreeBranch}</span>
                              </span>
                            )}
                          </span>
                        )}
                        {shortcutIdx !== undefined && (
                          <span className="hidden items-center sm:inline-flex">
                            <FooterKeyCap>{`${modKeyLabel}${shortcutIdx + 1}`}</FooterKeyCap>
                          </span>
                        )}
                      </div>
                    </div>

                    {/* Secondary Evidence / Preview Line */}
                    {(supportingLine || (!normalizedQuery && conv.message_count > 0)) && (
                      <div className="mt-1 flex min-w-0 items-start gap-1.5 text-[12px] leading-snug text-muted-foreground">
                        {badgeText && (
                          <span className="mt-px inline-flex h-[17px] shrink-0 items-center gap-0.5 rounded border border-border/80 bg-muted/70 px-1.5 text-[10px] font-semibold text-foreground/75">
                            {matchField === 'reasoning' && (
                              <Sparkles size={9.5} className="shrink-0" aria-hidden="true" />
                            )}
                            {badgeText}
                          </span>
                        )}
                        {supportingLine ? (
                          <p
                            className={`min-w-0 flex-1 ${
                              normalizedQuery && (matchField === 'content' || matchField === 'reasoning')
                                ? 'line-clamp-2'
                                : 'line-clamp-1'
                            }`}
                          >
                            {normalizedQuery ? (
                              <HighlightText text={supportingLine} query={normalizedQuery} />
                            ) : (
                              supportingLine
                            )}
                          </p>
                        ) : (
                          <span className="min-w-0 flex-1 truncate text-[11.5px] text-muted-foreground/80">
                            {runtimeLabel}
                          </span>
                        )}
                        {!normalizedQuery && conv.message_count > 0 && (
                          <Fragment>
                            <span className="shrink-0 text-[11px] tabular-nums text-muted-foreground/70">
                              {t.chatSearchMessagesCount.replace('{n}', String(conv.message_count))}
                            </span>
                          </Fragment>
                        )}
                      </div>
                    )}
                  </div>
                </div>
              )
            })
          ) : !searchFailed && (
            <div className="flex flex-col items-center justify-center px-6 py-10 text-center">
              <p className="text-[13.5px] font-medium text-foreground/85">
                {searching
                  ? t.chatSearchSearchingFullText
                  : scope !== 'all'
                    ? t.chatSearchEmptyFilteredTitle
                    : t.chatNoMatchingConversations}
              </p>
              {!searching && (
                <p className="mt-1 max-w-[380px] text-[12px] leading-relaxed text-muted-foreground">
                  {scope !== 'all' ? t.chatSearchEmptyFilteredHint : t.chatSearchEmptyHint}
                </p>
              )}
              {!searching && scope !== 'all' && (
                <div className="mt-3">
                  <Button
                    size="sm"
                    variant="default"
                    onClick={() => {
                      setScope('all')
                      setSelectedKey('')
                      inputRef.current?.focus()
                    }}
                  >
                    {t.chatSearchClearFilter}
                  </Button>
                </div>
              )}
            </div>
          )}
        </div>

        {/* Palette Footer: Status + Session Library Link + Keyboard Hints */}
        <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-t border-border/75 bg-muted/25 px-3.5 py-2 text-[11px] text-muted-foreground">
          <div className="flex min-w-0 items-center gap-2.5">
            {searching && selectableItems.length > 0 ? (
              <span role="status" className="truncate">{t.chatSearchSearchingFullText}</span>
            ) : currentBackendResult?.status === 'success' ? (
              <span className="tabular-nums">
                {t.chatSearchResultsCount.replace('{n}', String(selectableItems.length))}
              </span>
            ) : null}
            {onOpenSessionLibrary && (
              <Button size="sm" variant="ghost" onClick={onOpenSessionLibrary}>
                <span>{t.chatSearchOpenLibrary}</span>
                <ArrowUpRight size={12} aria-hidden="true" />
              </Button>
            )}
          </div>

          <div className="flex flex-wrap items-center justify-end gap-x-2.5 gap-y-1">
            <span className="inline-flex items-center gap-1 whitespace-nowrap">
              <FooterKeyCap>↑↓</FooterKeyCap>
              <span>{t.chatSearchHintMove}</span>
            </span>
            <span className="inline-flex items-center gap-1 whitespace-nowrap">
              <FooterKeyCap>↵</FooterKeyCap>
              <span>{t.chatSearchHintOpen}</span>
            </span>
            {onOpenInPopout && activeItem?.kind === 'conversation' && (
              <span className="hidden items-center gap-1 whitespace-nowrap sm:inline-flex">
                <FooterKeyCap>{`${modKeyLabel}↵`}</FooterKeyCap>
                <span>{t.chatSearchHintPopout}</span>
              </span>
            )}
            {scopePills.length > 1 && (
              <span className="hidden items-center gap-1 whitespace-nowrap sm:inline-flex">
                <FooterKeyCap>{isMac ? '⌥↑↓' : 'Alt+↑↓'}</FooterKeyCap>
                <span>{t.chatSearchHintScope}</span>
              </span>
            )}
            <span className="inline-flex items-center gap-1 whitespace-nowrap">
              <FooterKeyCap>Esc</FooterKeyCap>
              <span>{t.chatSearchHintClose}</span>
            </span>
          </div>
        </div>
    </dialog>,
    document.body,
  )
}
