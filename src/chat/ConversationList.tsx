import { Fragment, memo, useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import {
  Archive,
  Check,
  Clock,
  GitBranch,
  GitFork,
  GitMerge,
  GitPullRequest,
  GitPullRequestClosed,
  GitPullRequestDraft,
  Layers,
  Moon,
  Pin,
} from 'lucide-react'
import type { ChatProject, ChatSet, ConversationListItem } from './types'
import { i18n, type I18n, type Lang } from '../components/i18n'
import { AgentIcon } from '../components/AgentIcon'
import { chatApi, normalizeAgentRuntime } from './api'
import {
  displayConversationTitle,
  FORK_TITLE_SUFFIX,
  isPlaceholderTitle,
  isProvisionalTitle,
} from './conversationTitle'
import { SwapTitle } from './SwapTitle'
import {
  ConversationContextMenu,
  type ConversationMenuAnchor,
} from './ConversationContextMenu'
import { formatRelativeTime } from './sessionLibrary/format'
import { useGitBadge } from './dock/useGitBadge'
import {
  findCachedPullRequestForBranch,
  getPullRequestCacheVersion,
  subscribePullRequestCache,
  warmPullRequests,
} from './dock/pullRequestCache'
import { ProjectIcon } from './ProjectIcon'
import type { ConversationRunMark } from './hooks/useConversationRunMarks'
import type { ConversationWaitKind } from './runInteractionInbox'
import type { PullRequestItem, PullRequestState } from '../api/dockContracts'

const PR_STATE_GLYPH: Record<PullRequestState, { icon: typeof GitPullRequest; className: string }> = {
  open: { icon: GitPullRequest, className: 'text-success' },
  draft: { icon: GitPullRequestDraft, className: 'text-neutral-400 dark:text-neutral-500' },
  merged: { icon: GitMerge, className: 'text-violet-600 dark:text-violet-400' },
  closed: { icon: GitPullRequestClosed, className: 'text-danger' },
}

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

function externalAgentDisplayName(agentId: string): string {
  return EXTERNAL_AGENT_LABELS[agentId] ?? agentId
}

function prStateLabel(state: PullRequestState, t: I18n): string {
  return {
    open: t.prStateOpen,
    draft: t.prStateDraft,
    merged: t.prStateMerged,
    closed: t.prStateClosed,
  }[state]
}

export type SidebarWaitKind = ConversationWaitKind | 'delegation'

function waitingKindLabel(kind: SidebarWaitKind, t: I18n): string {
  if (kind === 'delegation') return t.chatWaitingSubtasks
  return kind === 'approval'
    ? t.chatWaitingApproval
    : kind === 'consent'
      ? t.chatWaitingConsent
      : t.chatWaitingInput
}

function ProjectBranch({ workdir }: { workdir: string }) {
  const { state } = useGitBadge(workdir)
  if (state?.status !== 'ready' || !state.head) return null
  return (
    <span className="ml-auto flex min-w-0 max-w-[45%] items-center gap-1" title={state.head}>
      <GitBranch size={11} className="shrink-0" aria-hidden="true" />
      <span className="min-w-0 truncate text-left" dir="rtl"><bdi dir="ltr">{state.head}</bdi></span>
    </span>
  )
}

/** 对话所属分组标签：优先「集 · 名」，否则项目名（按 project_id，退回 folder===项目名）。
 *  与 Sidebar 搜索弹层的显示逻辑一致。无归属时返回空串。 */
function conversationFolderLabel(
  conv: ConversationListItem,
  projects: ChatProject[],
  sets: ChatSet[],
  t: I18n,
): string {
  const setId = conv.set_id ?? conv.setId ?? null
  if (setId) {
    const setName = sets.find((s) => s.id === setId)?.name
    if (setName) return `${t.chatSetPrefix} · ${setName}`
  }
  const projectId = conv.project_id ?? conv.projectId ?? null
  const project = projectId
    ? projects.find((p) => p.id === projectId)
    : projects.find((p) => conv.folder === p.name)
  return project?.name ?? conv.folder ?? ''
}

/** 归档退场：比 `--kv-dur-fast`（150ms）略长，给 transitionend 漏触发时兜底卸行。 */
const ARCHIVE_EXIT_MS = 240

function setTitleScrollDuration(event: React.AnimationEvent<HTMLSpanElement>) {
  if (event.animationName !== 'kv-conv-title-scroll' || !(event.target instanceof HTMLElement)) return
  const viewport = event.currentTarget
  const overflow = event.target.scrollWidth - viewport.clientWidth
  // 动画开始时再测量，此时行尾按钮已经展开，标题也已打完。
  viewport.style.setProperty('--kv-title-scroll-duration', `${Math.max(1, overflow / 36)}s`)
}

function conversationUsesExternalAgent(conv: ConversationListItem): boolean {
  const runtime = normalizeAgentRuntime(conv)
  return runtime.kind === 'external' && Boolean(runtime.externalAgentId)
}

type ExitingRow = {
  item: ConversationListItem
  index: number
  /** 父列表已经摘掉过这一行；若之后又出现，视为归档失败，取消退场。 */
  detached: boolean
}

interface ConversationListProps {
  conversations: ConversationListItem[]
  currentConversationId?: string
  generatingConversationIds?: ReadonlySet<string>
  waitingConversations?: ReadonlyMap<string, SidebarWaitKind>
  titleGeneratingConversationIds?: ReadonlySet<string>
  conversationRunMarks?: ReadonlyMap<string, ConversationRunMark>
  scheduledTaskNamesByConversation?: ReadonlyMap<string, string[]>
  projects: ChatProject[]
  sets: ChatSet[]
  lang: Lang
  compact?: boolean
  /** Flat sidebar: title first, with optional ownership below. */
  cardLayout?: boolean
  showAssistantName?: boolean
  // 「最近」平铺列表用：在每条对话右侧显示其所属「集 / 项目」标签（与搜索弹层一致）。
  // 项目/集 tab 的嵌套列表不传（已在该分组下，标签冗余）。
  showFolderLabel?: boolean
  /** 「最近」平铺列表用：置顶对话（调用方已排在最前）归入「置顶」小标题下，与其余对话用分隔线隔开。 */
  groupPinned?: boolean
  /**
   * 集/项目下的手动排序。**不传 = 不可拖**（「最近」就不传：那里的语义是时间线）。
   * `scopeId` 写进容器的 `data-reorder-scope`，让 useInsertionReorder 只在本分组内取样。
   */
  reorder?: {
    scopeId: string
    draggingId: string | null
    startDrag: (e: React.PointerEvent<HTMLElement>, id: string) => void
  }
  onSelectConversation: (id: string, conversation?: ConversationListItem) => void
  onRenameConversation: (id: string, title: string) => Promise<void>
  onRegenerateConversationTitle: (id: string) => Promise<void>
  onTogglePinConversation: (id: string, pinned: boolean) => Promise<void>
  /** 一键归档（侧栏默认不再显示归档对话） */
  onArchiveConversation: (id: string) => Promise<void>
  onExportConversation: (id: string, title: string) => Promise<void>
  onDeleteConversation: (id: string) => Promise<void>
  onMoveConversationToProject: (id: string, projectId: string | undefined) => Promise<void>
  onMoveConversationToSet: (id: string, setId: string | undefined) => Promise<void>
  onOpenInPopout?: (id: string) => void | Promise<void>
}

export const ConversationList = memo(function ConversationList({
  conversations,
  currentConversationId,
  generatingConversationIds = new Set(),
  waitingConversations,
  titleGeneratingConversationIds = new Set(),
  conversationRunMarks,
  scheduledTaskNamesByConversation,
  projects,
  sets,
  lang,
  compact = false,
  cardLayout = false,
  showAssistantName = true,
  showFolderLabel = false,
  groupPinned = false,
  reorder,
  onSelectConversation,
  onRenameConversation,
  onRegenerateConversationTitle,
  onTogglePinConversation,
  onArchiveConversation,
  onExportConversation,
  onDeleteConversation,
  onMoveConversationToProject,
  onMoveConversationToSet,
  onOpenInPopout,
}: ConversationListProps) {
  const [menuState, setMenuState] = useState<{
    conversationId: string
    anchor: ConversationMenuAnchor
  } | null>(null)
  const [menuNativeSessionId, setMenuNativeSessionId] = useState<string | null>(null)
  const [menuNativeSessionLoading, setMenuNativeSessionLoading] = useState(false)
  const t = i18n[lang]
  const [renamingId, setRenamingId] = useState<string | null>(null)
  const [renameDraft, setRenameDraft] = useState('')
  const renameInputRef = useRef<HTMLInputElement>(null)
  const exitingRef = useRef<Map<string, ExitingRow>>(new Map())
  const exitTimersRef = useRef<Map<string, number>>(new Map())
  const [exitingIds, setExitingIds] = useState<ReadonlySet<string>>(() => new Set())
  const [snoozeClock, setSnoozeClock] = useState(Date.now)
  // 订阅共享 PR 缓存；侧栏不按行发起 gh 轮询，仅对有独立 worktree 的唯一仓库后台低频预热。
  useSyncExternalStore(
    subscribePullRequestCache,
    getPullRequestCacheVersion,
    getPullRequestCacheVersion,
  )
  const warmWorkdirsKey = useMemo(() => {
    const dirs = new Set<string>()
    for (const item of conversations) {
      const wtPath = item.worktree?.path?.trim()
      if (wtPath && item.worktree?.branch?.trim()) {
        const projectId = item.project_id ?? item.projectId
        const project = projects.find((p) => (projectId ? p.id === projectId : p.name === item.folder))
        dirs.add((project?.root_path ?? project?.rootPath)?.trim() || wtPath)
      }
    }
    return [...dirs].sort().join('\n')
  }, [conversations, projects])
  useEffect(() => {
    if (!warmWorkdirsKey) return
    for (const dir of warmWorkdirsKey.split('\n')) warmPullRequests(dir)
  }, [warmWorkdirsKey])

  useEffect(() => {
    const now = Date.now()
    let next = Infinity
    for (const item of conversations) {
      const until = item.triage?.snoozed_until
      if (until && until > now) next = Math.min(next, until)
    }
    if (next < Infinity) {
      const timer = window.setTimeout(() => setSnoozeClock(Date.now()), Math.min(next - now, 2_147_483_647))
      return () => window.clearTimeout(timer)
    }
  }, [conversations, snoozeClock])

  const finishExit = useCallback((id: string) => {
    const timer = exitTimersRef.current.get(id)
    if (timer !== undefined) {
      window.clearTimeout(timer)
      exitTimersRef.current.delete(id)
    }
    exitingRef.current.delete(id)
    setExitingIds((prev) => {
      if (!prev.has(id)) return prev
      const next = new Set(prev)
      next.delete(id)
      return next
    })
  }, [])

  const displayedConversations = useMemo(() => {
    if (exitingIds.size === 0) return conversations
    const present = new Set(conversations.map((item) => item.id))
    const extras = [...exitingRef.current.values()]
      .filter((row) => !present.has(row.item.id))
      .sort((a, b) => a.index - b.index)
    if (extras.length === 0) return conversations
    const list = [...conversations]
    for (const row of extras) {
      list.splice(Math.min(row.index, list.length), 0, row.item)
    }
    return list
  }, [conversations, exitingIds])

  const menuConversation = menuState
    ? displayedConversations.find((c) => c.id === menuState.conversationId)
    : undefined
  const menuUsesExternalAgent = Boolean(
    menuConversation && conversationUsesExternalAgent(menuConversation),
  )

  const menuConversationId = menuConversation?.id ?? null

  useEffect(() => {
    if (!menuConversationId || !menuUsesExternalAgent) {
      setMenuNativeSessionId(null)
      setMenuNativeSessionLoading(false)
      return
    }
    const conversationId = menuConversationId
    let cancelled = false
    setMenuNativeSessionLoading(true)
    setMenuNativeSessionId(null)
    void chatApi
      .getExternalNativeSessionId(conversationId)
      .then((id) => {
        if (!cancelled) setMenuNativeSessionId(id)
      })
      .catch(() => {
        if (!cancelled) setMenuNativeSessionId(null)
      })
      .finally(() => {
        if (!cancelled) setMenuNativeSessionLoading(false)
      })
    return () => {
      cancelled = true
    }
  }, [menuConversationId, menuUsesExternalAgent])

  useEffect(() => {
    if (exitingIds.size === 0) return
    const present = new Set(conversations.map((item) => item.id))
    for (const id of exitingIds) {
      const row = exitingRef.current.get(id)
      if (!row) continue
      if (!present.has(id)) {
        row.detached = true
        continue
      }
      if (row.detached) finishExit(id)
    }
  }, [conversations, exitingIds, finishExit])

  useEffect(() => {
    const timers = exitTimersRef.current
    return () => {
      for (const timer of timers.values()) window.clearTimeout(timer)
    }
  }, [])

  useEffect(() => {
    if (renamingId) {
      renameInputRef.current?.focus()
      renameInputRef.current?.select()
    }
  }, [renamingId])

  /** 右键在光标处弹出菜单（不再用行尾 ⋯ / 图钉按钮）。 */
  const openMenuAtPointer = (conversationId: string, clientX: number, clientY: number) => {
    setMenuState({
      conversationId,
      anchor: { left: clientX, top: clientY },
    })
  }

  const startRename = (conv: ConversationListItem) => {
    setRenamingId(conv.id)
    setRenameDraft(displayConversationTitle(conv.title, conv.preview))
    setMenuState(null)
  }

  const commitRename = async (conversationId: string) => {
    const nextTitle = renameDraft.trim()
    setRenamingId(null)
    if (!nextTitle || isPlaceholderTitle(nextTitle)) return
    const conv = conversations.find((c) => c.id === conversationId)
    if (!conv || conv.title === nextTitle) return
    // 未改动即不提交：列表显示的是整理过的标题（占位回落、去 Markdown），不能因为失焦就把它写回。
    if (nextTitle === displayConversationTitle(conv.title, conv.preview)) return
    await onRenameConversation(conversationId, nextTitle)
  }

  const beginArchive = (conv: ConversationListItem, index: number) => {
    if (!exitingRef.current.has(conv.id)) {
      exitingRef.current.set(conv.id, { item: conv, index, detached: false })
      setExitingIds((prev) => {
        const next = new Set(prev)
        next.add(conv.id)
        return next
      })
      exitTimersRef.current.set(
        conv.id,
        window.setTimeout(() => finishExit(conv.id), ARCHIVE_EXIT_MS),
      )
    }
    void onArchiveConversation(conv.id)
  }

  if (displayedConversations.length === 0) {
    return null
  }

  return (
    <>
      <div
        className={cardLayout ? 'space-y-0.5 py-0.5' : compact ? 'py-0.5' : 'space-y-0.5 py-1'}
        data-reorder-scope={reorder?.scopeId}
      >
        {displayedConversations.map((conv, index) => {
          const active = currentConversationId === conv.id
          const waitingKind = waitingConversations?.get(conv.id)
          const waitLabel = waitingKind ? waitingKindLabel(waitingKind, t) : undefined
          const isWaiting = Boolean(waitingKind)
          const isGenerating = !isWaiting && generatingConversationIds.has(conv.id)
          const runMark = isWaiting || isGenerating
            ? undefined
            : conversationRunMarks?.get(conv.id) ?? (conv.triage?.unread && !active ? 'unread' : undefined)
          const snoozedUntil = conv.triage?.snoozed_until
          const snoozed = snoozedUntil && snoozedUntil > Date.now()
          const triageLabel = snoozed
            ? (lang === 'zh' ? '稍后处理' : 'Snoozed until') + ' ' + new Date(snoozedUntil).toLocaleString(lang)
            : conv.triage?.settled ? (lang === 'zh' ? '已处理' : 'Settled') : ''
          const runMarkLabel = runMark === 'unread' ? t.chatReplyUnread
            : runMark === 'failed' ? t.chatReplyFailed
              : undefined
          const isTitleGenerating = titleGeneratingConversationIds.has(conv.id)
          const isRenaming = renamingId === conv.id
          const isExiting = exitingIds.has(conv.id)
          const folderLabel = showFolderLabel || cardLayout ? conversationFolderLabel(conv, projects, sets, t) : ''
          const setId = conv.set_id ?? conv.setId
          const ownerSet = setId ? sets.find(item => item.id === setId) : undefined
          const projectId = conv.project_id ?? conv.projectId
          const project = !setId
            ? projects.find(item => projectId ? item.id === projectId : Boolean(conv.folder && item.name === conv.folder))
            : undefined
          const folderGlyph = cardLayout && folderLabel
            ? setId
              ? <Layers size={14} className="shrink-0" style={ownerSet?.color ? { color: ownerSet.color } : undefined} aria-hidden="true" />
              : <ProjectIcon workdir={project ? project.root_path ?? project.rootPath : undefined} color={project?.color} name={project?.name ?? folderLabel} />
            : null
          const projectWorkdir = project ? project.root_path ?? project.rootPath : undefined
          const worktreeBranch = conv.worktree?.branch?.trim() || ''
          const prItem: PullRequestItem | null = worktreeBranch
            ? findCachedPullRequestForBranch([conv.worktree?.path, projectWorkdir], worktreeBranch)
            : null
          const prTooltip = prItem
            ? `PR #${prItem.number} · ${prStateLabel(prItem.state, t)}${prItem.checks === 'failure' ? ` · ${t.prChecksFailure}` : ''}`
            : ''
          const runtime = normalizeAgentRuntime(conv)
          const externalAgentId = runtime.kind === 'external' ? runtime.externalAgentId || null : null
          const externalAgentLabel = externalAgentId ? externalAgentDisplayName(externalAgentId) : ''
          const scheduledTaskNames = scheduledTaskNamesByConversation?.get(conv.id)
          const scheduledTasksTitle = scheduledTaskNames
            ? t.chatConversationScheduledTasks + scheduledTaskNames.join(lang === 'zh' ? '、' : ', ')
            : ''
          // 左槽优先级：PR 状态 > 定时任务 > 普通运行点；PR 与定时同时存在时，定时时钟顺移至右槽。
          const leadUsesPr = Boolean(prItem)
          const leadUsesClock = !leadUsesPr && Boolean(scheduledTasksTitle)
          const clockSpilledToTrailing = leadUsesPr && Boolean(scheduledTasksTitle)
          // 分支对话：把「（分支）」后缀从可截断的标题里拆出，改成轻量图标，避免与 Git 分支混淆。
          const isFork = Boolean(conv.forked_from ?? conv.forkedFrom)
          const listedTitle = displayConversationTitle(conv.title, conv.preview)
          const displayTitle =
            isFork && listedTitle.endsWith(FORK_TITLE_SUFFIX)
              ? listedTitle.slice(0, -FORK_TITLE_SUFFIX.length)
              : listedTitle
          const visibleTitle = displayTitle || t.chatLibUntitled
          const isDragging = reorder?.draggingId === conv.id
          const updatedAt = conv.updated_at ?? 0
          // 行内不放时间与归属文字，统一收进悬停提示；悬停/聚焦时才算，不必为了「x 分钟前」定时重绘整列表。
          // 列表只显示标题第一行，提示里给完整标题。
          const fullTitle = !isPlaceholderTitle(conv.title) && conv.title?.includes('\n')
            ? conv.title.trim()
            : visibleTitle
          const describeRow = () => [
            isGenerating || isTitleGenerating
              ? t.chatTitleGenerating.replace('{title}', fullTitle)
              : fullTitle,
            waitLabel,
            externalAgentLabel,
            !cardLayout ? folderLabel : '',
            worktreeBranch ? `${t.chatWorktreeBranch}${worktreeBranch}` : '',
            prTooltip,
            runMarkLabel,
            triageLabel,
            scheduledTasksTitle,
            formatRelativeTime(updatedAt, t),
          ].filter(Boolean).join('\n')
          const showRowTooltip = (e: React.SyntheticEvent<HTMLElement>) => {
            e.currentTarget.title = describeRow()
          }
          const pinnedHeader = groupPinned && conv.pinned && index === 0
          const pinnedDivider = groupPinned && !conv.pinned && index > 0
            && Boolean(displayedConversations[index - 1]?.pinned)

          const groupMarker = pinnedHeader
            ? <div className="px-2 pb-0.5 pt-1 text-[11px] font-medium text-neutral-400 dark:text-neutral-500">{t.chatPinnedGroup}</div>
            : pinnedDivider
              ? <div className="mx-2 my-1.5 h-px bg-neutral-900/[0.06]" role="separator" />
              : null
          if (isRenaming) {
            return (
            <Fragment key={conv.id}>
            {groupMarker}
              <div
                className={`kv-conv-exit${isExiting ? ' is-exiting' : ''}`}
                aria-hidden={isExiting || undefined}
              >
                <div
                  data-reorder-id={conv.id}
                  className={`kv-conv-row group relative flex min-w-0 items-center rounded-lg ${
                    isDragging ? 'is-dragging ' : ''
                  }${active ? 'is-active' : ''}`}
                >
                  <input
                    ref={renameInputRef}
                    type="text"
                    value={renameDraft}
                    onChange={(e) => setRenameDraft(e.target.value)}
                    onBlur={() => void commitRename(conv.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        void commitRename(conv.id)
                      }
                      if (e.key === 'Escape') {
                        setRenamingId(null)
                      }
                    }}
                    className={`min-w-0 flex-1 border-0 bg-transparent text-left outline-none focus:ring-0 ${
                      cardLayout
                        ? 'h-[58px] pl-[26px] pr-2 pb-[30px] pt-2 text-[13px] leading-5'
                        : compact
                        ? 'h-8 pl-[26px] pr-1.5 text-[13px] leading-5'
                        : 'pl-[26px] pr-2.5 py-2 text-[13px]'
                    } text-neutral-900`}
                    placeholder={t.chatLibUntitled}
                  />
                </div>
              </div>
            </Fragment>
            )
          }

          const leadStatusLabel = isWaiting
            ? waitLabel
            : isGenerating
              ? t.chatGenerating
              : undefined
          const prMeta = prItem ? PR_STATE_GLYPH[prItem.state] : null
          const PrIcon = prMeta?.icon
          // 外框固定 18×18，内图标始终取偶数像素（10 / 14），保证与 SVG 圆环严格同心不偏半像素。
          const leadIconSize = isWaiting || isGenerating ? 10 : 14
          const leadCornerTone = isWaiting
            ? 'waiting'
            : runMark === 'unread'
              ? 'unread'
              : runMark === 'failed'
                ? 'failed'
                : leadUsesPr && prItem?.state === 'open' && prItem.checks === 'failure'
                  ? 'ci-fail'
                  : undefined

          return (
          <Fragment key={conv.id}>
          {groupMarker}
            <div
              className={`kv-conv-exit${isExiting ? ' is-exiting' : ''}`}
              aria-hidden={isExiting || undefined}
              onTransitionEnd={(event) => {
                if (event.target !== event.currentTarget) return
                if (
                  event.propertyName !== 'grid-template-rows'
                  && event.propertyName !== 'opacity'
                ) return
                finishExit(conv.id)
              }}
            >
              <div
                data-reorder-id={conv.id}
                onPointerDown={reorder ? (e) => reorder.startDrag(e, conv.id) : undefined}
                onContextMenu={(e) => {
                  e.preventDefault()
                  e.stopPropagation()
                  openMenuAtPointer(conv.id, e.clientX, e.clientY)
                }}
                className={`kv-conv-row group relative flex min-w-0 items-center rounded-lg ${
                  isDragging ? 'is-dragging ' : ''
                }${active ? 'is-active' : ''}`}
              >
              <span className={`pointer-events-none absolute left-1.5 flex h-5 w-[18px] items-center justify-center ${cardLayout ? 'top-2' : 'top-1/2 -translate-y-1/2'}`}>
                {leadUsesPr || leadUsesClock ? (
                  <span
                    className="kv-lead-icon"
                    data-running={isGenerating ? '' : undefined}
                    data-waiting={isWaiting ? '' : undefined}
                    aria-label={leadStatusLabel ?? (leadUsesPr ? prTooltip : scheduledTasksTitle)}
                    role={isWaiting || isGenerating ? 'status' : 'img'}
                  >
                    {isWaiting && (
                      <svg className="kv-lead-wait-ring" viewBox="0 0 18 18" aria-hidden="true">
                        <circle cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="3.2 2.4" strokeLinecap="round" />
                      </svg>
                    )}
                    {isGenerating && (
                      <svg className="kv-lead-orbit-ring" viewBox="0 0 18 18" aria-hidden="true">
                        <circle className="kv-lead-orbit-track" cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" />
                        <circle cx="9" cy="9" r="8" fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="16 35" strokeLinecap="round" />
                      </svg>
                    )}
                    {leadUsesPr && PrIcon && prMeta ? (
                      <PrIcon size={leadIconSize} strokeWidth={2.1} className={`kv-lead-glyph ${prMeta.className}`} aria-hidden="true" />
                    ) : (
                      <Clock size={leadIconSize} strokeWidth={1.95} className="kv-lead-glyph text-neutral-400 dark:text-neutral-500" aria-hidden="true" />
                    )}
                    {leadCornerTone && (
                      <span className={`kv-lead-corner-dot is-${leadCornerTone}`} aria-hidden="true" />
                    )}
                  </span>
                ) : (
                  <span
                    className="kv-run-mark"
                    data-running={isGenerating ? '' : undefined}
                    data-waiting={isWaiting ? '' : undefined}
                    data-mark={runMark}
                    aria-hidden={!(isGenerating || isWaiting) || undefined}
                    aria-label={leadStatusLabel}
                    role={isGenerating || isWaiting ? 'status' : undefined}
                  >
                    {/* 点阵只在运行时挂载：空闲行不多出 9 个节点，挂载即触发绽开动画 */}
                    {isGenerating && (
                      <span className="kv-run-mark-ring" aria-hidden="true">
                        <i /><i /><i /><i /><i /><i /><i /><i /><i />
                      </span>
                    )}
                    {isWaiting && (
                      <span className="kv-wait-mark" aria-hidden="true">
                        <span className="kv-wait-halo" />
                        <span className="kv-wait-core" />
                      </span>
                    )}
                  </span>
                )}
              </span>
              <button
                type="button"
                aria-label={cardLayout ? visibleTitle : undefined}
                aria-description={waitLabel ?? runMarkLabel}
                onClick={() => onSelectConversation(conv.id, conv)}
                onDoubleClick={(e) => {
                  e.preventDefault()
                  e.stopPropagation()
                  startRename(conv)
                }}
                className={`kv-conv-title min-w-0 flex-1 text-left outline-none transition-colors ${
                  cardLayout
                    ? 'pl-[26px] pr-2 py-2 text-[13px] leading-5'
                    : compact
                    ? 'h-8 pl-[26px] pr-1 text-[13px] leading-5'
                    : 'pl-[26px] pr-2 py-2 text-[13px]'
                }`}
                onMouseEnter={showRowTooltip}
                onFocus={showRowTooltip}
              >
                <span className="flex min-w-0 items-center gap-1">
                  {/* 边缘渐隐替代省略号；模型标题替换时打字机逐字打出，悬停平滑滚动看全文。 */}
                  <span
                    className="kv-conv-title-window min-w-0 flex-1 overflow-hidden"
                    onAnimationStart={setTitleScrollDuration}
                  >
                    <SwapTitle
                      text={visibleTitle}
                      className={`kv-conv-title-text block w-max whitespace-nowrap pr-2.5${
                        isTitleGenerating
                        || (isGenerating && isProvisionalTitle(displayTitle, conv.preview))
                          ? ' kv-title-provisional'
                          : ''
                      }`}
                    />
                  </span>
                  {isFork && (
                    <span
                      className="flex shrink-0 text-neutral-400 dark:text-neutral-500"
                      title={t.chatForkedFromOther}
                    >
                      <GitFork size={12} strokeWidth={1.9} aria-hidden="true" />
                    </span>
                  )}
                </span>
                {cardLayout && (
                  <span className={`mt-0.5 flex h-5 min-w-0 items-center gap-1.5 text-[11px] font-normal text-neutral-500 ${waitLabel ? 'pr-20' : clockSpilledToTrailing || externalAgentId ? 'pr-16' : 'pr-12'}`}>
                    {folderLabel && <>
                      {folderGlyph}
                      <span className="min-w-0 flex-1 truncate" title={folderLabel}>
                        {folderLabel}
                      </span>
                    </>}
                    {worktreeBranch ? (
                      <span className="ml-auto flex min-w-0 max-w-[50%] items-center gap-1" title={worktreeBranch}>
                        <GitBranch size={11} className="shrink-0" aria-hidden="true" />
                        <span className="min-w-0 truncate text-left" dir="rtl"><bdi dir="ltr">{worktreeBranch}</bdi></span>
                      </span>
                    ) : (
                      projectWorkdir && <ProjectBranch workdir={projectWorkdir} />
                    )}
                    {prItem && prMeta && (
                      <span className={`shrink-0 font-medium ${prMeta.className}`} title={prTooltip}>
                        #{prItem.number}
                      </span>
                    )}
                  </span>
                )}
                {showAssistantName && (conv.assistant_name ?? conv.assistantName) && (
                  <span className="mt-0.5 block truncate text-[11px] font-normal text-neutral-400 dark:text-neutral-500">
                    {(conv.assistant_name ?? conv.assistantName)}
                  </span>
                )}
              </button>
              {/* 行尾状态（优化版 2 + 细节 B）：[临时等待微标][worktree 分支标][钉][triage][溢出时钟][本地 CLI 图标]。
                  悬停或键盘焦点时整体换成置顶 + 归档（槽宽由 CSS 撑开）。 */}
              <div
                className={`kv-conv-trailing ${cardLayout ? 'absolute right-1 bottom-[7px]' : 'relative mr-1'} flex h-[22px] shrink-0 items-center justify-end`}
                data-pinned={conv.pinned ? '' : undefined}
              >
                <span className={`kv-conv-meta pointer-events-none flex items-center gap-1.5 pr-0.5 ${cardLayout ? 'text-neutral-500' : 'text-neutral-400 dark:text-neutral-500'}`}>
                  {waitLabel && (
                    <span className="kv-conv-wait-pill">{waitLabel}</span>
                  )}
                  {!cardLayout && worktreeBranch && (
                    <span className="flex shrink-0" aria-label={`${t.chatWorktreeBranch}${worktreeBranch}`}>
                      <GitBranch size={12} strokeWidth={2} aria-hidden="true" />
                    </span>
                  )}
                  {conv.pinned && !groupPinned && <Pin size={12} strokeWidth={2} className="shrink-0" aria-hidden="true" />}
                  {triageLabel && (snoozed
                    ? <Moon size={12} aria-label={triageLabel} />
                    : <Check size={12} aria-label={triageLabel} />)}
                  {clockSpilledToTrailing && (
                    <Clock size={12} strokeWidth={1.85} className="shrink-0" aria-label={scheduledTasksTitle} />
                  )}
                  {externalAgentId && (
                    <span className="kv-conv-cli-icon flex shrink-0" aria-label={externalAgentLabel}>
                      <AgentIcon id={externalAgentId} size={14} />
                    </span>
                  )}
                </span>
                <div className="kv-conv-actions absolute inset-y-0 right-0 flex items-center gap-0.5">
                  <button
                    type="button"
                    data-no-drag
                    onClick={(e) => {
                      e.stopPropagation()
                      void onTogglePinConversation(conv.id, !conv.pinned)
                    }}
                    className={`shrink-0 rounded-md p-0.5 hover:bg-neutral-900/[0.06] ${
                      conv.pinned ? 'text-neutral-700' : 'text-neutral-400 hover:text-neutral-700'
                    }`}
                    aria-label={conv.pinned ? t.chatUnpin : t.chatPin}
                    title={conv.pinned ? t.chatUnpin : t.chatPin}
                  >
                    <Pin size={14} strokeWidth={conv.pinned ? 2.5 : 1.75} />
                  </button>
                  <button
                    type="button"
                    data-no-drag
                    onClick={(e) => {
                      e.stopPropagation()
                      beginArchive(conv, index)
                    }}
                    className="shrink-0 rounded-md p-0.5 text-neutral-400 hover:bg-neutral-900/[0.06] hover:text-neutral-700"
                    aria-label={t.chatLibArchive}
                    title={t.chatLibArchive}
                  >
                    <Archive size={14} strokeWidth={1.75} />
                  </button>
                </div>
              </div>

              </div>
            </div>
          </Fragment>
          )
        })}
      </div>

      {menuState && menuConversation && (
        <ConversationContextMenu
          anchor={menuState.anchor}
          conversationFolder={menuConversation.folder}
          conversationProjectId={menuConversation.project_id ?? menuConversation.projectId ?? null}
          conversationSetId={menuConversation.set_id ?? menuConversation.setId ?? null}
          isBotConversation={Boolean(menuConversation.bot_id ?? menuConversation.botId)}
          projects={projects}
          sets={sets}
          lang={lang}
          canRegenerateTitle={(menuConversation.message_count ?? 0) > 0}
          regeneratingTitle={titleGeneratingConversationIds.has(menuConversation.id)}
          showNativeSession={menuUsesExternalAgent}
          nativeSessionId={menuNativeSessionId}
          nativeSessionLoading={menuNativeSessionLoading}
          onRegenerateTitle={() => void onRegenerateConversationTitle(menuConversation.id)}
          onExport={() => void onExportConversation(
            menuConversation.id,
            displayConversationTitle(menuConversation.title, menuConversation.preview)
              || t.chatLibUntitled,
          )}
          onMoveToProject={(projectId) => void onMoveConversationToProject(menuConversation.id, projectId)}
          onMoveToSet={(setId) => void onMoveConversationToSet(menuConversation.id, setId)}
          onOpenInPopout={onOpenInPopout ? () => void onOpenInPopout(menuConversation.id) : undefined}
          onDelete={() => void onDeleteConversation(menuConversation.id)}
          onClose={() => setMenuState(null)}
        />
      )}
    </>
  )
})
