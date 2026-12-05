import { FolderIcon as FolderOpen } from '../../components/FileIcon'
// 标题栏工作区面板，参照 T3 Code 的 ThreadDetailsPanel：
// 段一 = 项目行 / Open in 拆分按钮；段二 = 分支 / Git 主操作拆分按钮 / Changes（仅项目对话）；
// 段三 = 历史分支；段四 = 后台任务 / 子代理。
// Git 数据来自 useGitBadge（只在面板可见时订阅），主操作规则见 workspaceGitAction。
// 位置：面板贴对话区右缘；内联常驻时通过 --chat-details-inset 让出内容宽度。
import { useCallback, useContext, useEffect, useInsertionEffect, useLayoutEffect, useRef, useState, useSyncExternalStore } from 'react'
import { createPortal } from 'react-dom'
import CursorIcon from '@lobehub/icons/es/Cursor/components/Mono'
import WindsurfIcon from '@lobehub/icons/es/Windsurf/components/Mono'
import { Activity, ArrowDown, ArrowUp, Check, ChevronRight, CloudDownload, CloudUpload, Code2, FileDiff, FolderGit2, GitBranch, GitCommitHorizontal, Globe, Laptop, Loader2, Monitor, SlidersHorizontal, Square, SquareMenu } from 'lucide-react'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { i18n, type Lang } from '../../components/i18n'
import type { GitBranchesResult } from '../../api/dockContracts'
import type { BackgroundTaskInfo } from '../../api/tauri'
import { getRememberedEditor, getWorkspaceItemOverrides, getWorkspacePanelOpen, rememberEditor, rememberWorkspaceItemOverrides, rememberWorkspacePanelOpen, subscribeWorkspacePanelOpen } from '../persistence'
import { chatApi } from '../api'
import { ChatRouteActiveContext } from '../chatRouteActiveContext'
import { ConversationHistoryBranches, type HistoryBranchActions } from '../ConversationHistoryBranches'
import { SharedSubagentGroup } from '../SharedSubagentGroup'
import { useExternalSubagentMembers } from '../useExternalSubagentMembers'
import type { ChatMessage, ConversationContextState } from '../types'
import { dockApi } from './api'
import { PANEL_ICON, PANEL_SCOPE_ATTR, PanelRow, PanelSection, PanelSkeletonRows, SplitRow } from './WorkspacePanelParts'
import { motionClass, usePresence } from './workspacePanelMotion'
import { SubagentDialog, SubagentSidebar } from '../AgentHub'
import { AgentAvatar } from '../AgentAvatar'
import { BackgroundTaskIcon } from './BackgroundTaskIcon'
import { AgentStatus } from '../AgentProgress'
import { DelegationTaskListRow } from '../AgentHub'
import { isDelegationPending, useDelegationProjection, type DelegationChild } from '../delegation'
import { useSubagentRoster } from '../useSubagentRoster'
import { subagentsApi, type SubagentView } from '../../api/subagents'
import { useGitBadge } from './useGitBadge'
import { stopBackgroundTask, useBackgroundTasks } from '../useBackgroundTasks'
import { formatTaskElapsed, partitionTasks } from '../backgroundTasks'
import { defaultCommitMessage, resolveGitMenu, resolveGitQuickAction, type GitAction, type GitHint } from './workspaceGitAction'
import { WorkspaceBranchPicker, type BranchPick } from './WorkspaceBranchPicker'
import { WorkspaceItemsMenu } from './WorkspaceItemsMenu'
import { WORKSPACE_ITEMS, resolveWorkspaceItems, toggleWorkspaceItem, type WorkspaceItemId } from './workspaceItems'
import { WorkspaceContextSection, WorkspaceUsageSection, type WorkspaceUsageSource } from './WorkspaceUsageSection'
import { WorkspacePublishForm } from './WorkspacePublishForm'

/** 对话环境（参照 T3 的 Local / New worktree）：只有还没开始的项目对话能选，开始后锁定。 */
export type WorkspaceEnvironment = {
  worktree: boolean
  /** 已建好的 worktree 分支；为空表示尚未创建。 */
  worktreeBranch: string | null
  locked: boolean
  onChange: (worktree: boolean) => void
}

type WorkspaceActionsMenuProps = {
  workdir: string
  /** 关联项目名；为空表示无项目对话：按领域规则不显示 Git，内联面板默认收起。 */
  projectName: string | null
  conversationId: string | null
  conversationMessages?: readonly ChatMessage[]
  externalAgentId?: string
  dockOpen: boolean
  lang: Lang
  /** 弹出窗口没有右栏，始终以浮层打开。 */
  inlineAllowed?: boolean
  readOnly?: boolean
  onOpenGitPanel?: () => void
  onOpenTasks?: () => void
  /** 卡片开合变化：Chat 用它把右侧 dock 收起来，避免「卡片 + 竖栏」同时出现。 */
  onExpandedChange?: (open: boolean) => void
  onOpenConversation?: (id: string) => void
  historyBranches?: HistoryBranchActions | null
  environment?: WorkspaceEnvironment | null
  usage?: WorkspaceUsageSource | null
  contextState?: ConversationContextState | null
}

const EDITOR_LABELS: Record<string, string> = { vscode: 'VS Code', cursor: 'Cursor', zed: 'Zed', windsurf: 'Windsurf' }

function OpenTargetIcon({ id }: { id: string }) {
  switch (id) {
    case 'vscode': return <img src="/editor-icons/vscode.png" alt="" width={16} height={16} className={PANEL_ICON} draggable={false} />
    case 'cursor': return <CursorIcon size={16} className={PANEL_ICON} aria-hidden="true" />
    case 'windsurf': return <WindsurfIcon size={16} className={PANEL_ICON} aria-hidden="true" />
    case 'zed': return <span aria-hidden="true" className={`${PANEL_ICON} bg-current`} style={{ maskImage: 'url("/editor-icons/zed.svg")', maskSize: 'contain', maskRepeat: 'no-repeat', maskPosition: 'center' }} />
    case 'file-manager': return <FolderOpen open className={PANEL_ICON} />
    default: return <Code2 className={PANEL_ICON} />
  }
}

function WorkspaceTaskRow({ task, conversationId, lang, onOpen }: {
  task: BackgroundTaskInfo; conversationId: string; lang: Lang; onOpen?: () => void
}) {
  const t = i18n[lang]
  const [stopping, setStopping] = useState(false)
  const running = task.status === 'running'
  const status = task.status === 'completed' ? t.chatBgStatusCompleted
    : task.status === 'failed' ? t.chatBgStatusFailed : t.chatBgStatusStopped
  const stop = async () => {
    setStopping(true)
    try { await stopBackgroundTask(conversationId, task) }
    catch (error) { notifyError(error instanceof Error ? error.message : String(error)) }
    finally { setStopping(false) }
  }
  return <div className="group/task flex items-center">
    <PanelRow icon={<BackgroundTaskIcon kind={task.kind} className={PANEL_ICON} />} title={[task.title, task.summary].filter(Boolean).join('\n')} onClick={onOpen}>
      <span className="flex min-w-0 flex-1 flex-col">
        <span className="truncate leading-4">{task.title}</span>
        {task.summary && <span className="truncate text-[11px] font-normal leading-4 text-neutral-400">{task.summary}</span>}
      </span>
      <span className={`shrink-0 text-[11px] font-normal tabular-nums ${task.status === 'failed' ? 'text-red-500' : 'text-neutral-400'}`}>
        {running ? formatTaskElapsed(task.elapsedSecs) : status}
      </span>
    </PanelRow>
    {running && <IconButton
      label={t.chatKillNamed.replace('{name}', task.title)} size="sm" variant="ghost" disabled={stopping}
      className="shrink-0 opacity-0 transition-opacity focus-visible:opacity-100 group-hover/task:opacity-100"
      onClick={() => void stop()}
    >
      {stopping ? <Loader2 size={12} className="animate-spin" /> : <Square size={12} strokeWidth={2} />}
    </IconButton>}
  </div>
}
const ITEM = 'kv-menu-row w-full text-neutral-800 transition-colors hover:bg-neutral-100 disabled:opacity-50'
/** 动作结果在按钮原位停留的时长。 */
const SUCCESS_VISIBLE_MS = 4000
const PANEL_WIDTH = 300
const PANEL_GAP = 16
/** 面板离窗口/对话区右缘的最小距离。 */
const PANEL_EDGE = 8
/** 内联展开后对话列至少保留的宽度，否则改为浮层。 */
const MIN_CHAT_WIDTH = 600
const MIN_INLINE_HEIGHT = 240

/**
 * 元素在布局落定后的位置：扣掉祖先上正在播放的平移动画。
 *
 * 侧栏 / Dock 开合时主区由 usePanelShiftMotion 从旧位置平移到新位置，回到会话页时主区还有入场位移；
 * 这些动画开始的那一帧恰好是尺寸变化、触发测量的时刻，直接读 getBoundingClientRect 会把面板钉在
 * 动画起点，动画播完也不再更新（只动 transform 不触发 ResizeObserver）。
 */
function settledRect(element: Element): { top: number; right: number; bottom: number } {
  const rect = element.getBoundingClientRect()
  let dx = 0
  let dy = 0
  for (let node: Element | null = element; node; node = node.parentElement) {
    if (typeof node.getAnimations !== 'function' || node.getAnimations().length === 0) continue
    const transform = getComputedStyle(node).transform
    if (!transform || transform === 'none') continue
    try {
      const matrix = new DOMMatrixReadOnly(transform)
      dx += matrix.m41
      dy += matrix.m42
    } catch {
      // 无法解析时按未变换处理。
    }
  }
  return { top: rect.top - dy, right: rect.right - dx, bottom: rect.bottom - dy }
}

/** 依据对话主区实际宽度（已扣除侧栏）判断能否内联常驻。 */
function useInlineRoom(enabled: boolean, dockOpen: boolean) {
  const [room, setRoom] = useState(false)
  useLayoutEffect(() => {
    if (!enabled) {
      setRoom(false)
      return
    }
    const pane = document.querySelector<HTMLElement>('.chat-main-pane')
    const measure = () => {
      const width = pane?.getBoundingClientRect().width || window.innerWidth
      setRoom((!dockOpen || Boolean(pane)) && width - PANEL_WIDTH - PANEL_GAP >= MIN_CHAT_WIDTH && window.innerHeight >= MIN_INLINE_HEIGHT)
    }
    measure()
    const observer = pane && typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null
    if (pane) observer?.observe(pane)
    window.addEventListener('resize', measure)
    return () => {
      observer?.disconnect()
      window.removeEventListener('resize', measure)
    }
  }, [enabled, dockOpen])
  return enabled && room
}

export function WorkspaceActionsMenu(props: WorkspaceActionsMenuProps) {
  const active = useContext(ChatRouteActiveContext)
  const inline = useInlineRoom(active && (props.inlineAllowed ?? true), props.dockOpen)
  // 同一工作目录的对话共用面板和 Git 订阅。
  return active ? <WorkspaceActionsPanel key={props.workdir} {...props} inline={inline} /> : null
}

function WorkspaceActionsPanel({
  workdir,
  projectName,
  conversationId,
  conversationMessages,
  externalAgentId,
  dockOpen,
  lang,
  inline,
  readOnly = false,
  onOpenGitPanel,
  onOpenTasks,
  onExpandedChange,
  onOpenConversation,
  historyBranches,
  environment,
  usage,
  contextState,
}: WorkspaceActionsMenuProps & { inline: boolean }) {
  const t = i18n[lang]
  const autoOpen = useSyncExternalStore(subscribeWorkspacePanelOpen, getWorkspacePanelOpen)
  const [previousConversationId, setPreviousConversationId] = useState(conversationId)
  const [popoverOpen, setPopoverOpen] = useState(false)
  // 卡片内的子代理详情：在卡片里弹浮层，不再打开右侧 dock（用户只要求「面板不要单开侧栏」）。
  const [subagentPeek, setSubagentPeek] = useState<{ agentId: string; title: string } | null>(null)
  const [itemsMenu, setItemsMenu] = useState<{ x: number; y: number } | null>(null)
  const [publishing, setPublishing] = useState(false)
  const conversationChanged = previousConversationId !== conversationId
  if (conversationChanged) {
    setPreviousConversationId(conversationId)
    setPopoverOpen(false)
    setItemsMenu(null)
    setPublishing(false)
  }
  const open = inline ? (autoOpen ?? Boolean(projectName)) : !conversationChanged && popoverOpen
  const presence = usePresence(open, conversationChanged)
  const panelMotion = !inline || presence.closing ? motionClass(presence.closing) : ''
  const showGit = Boolean(projectName)
  const { state, diffStat, loading: gitLoading, applyMutationState, refresh } = useGitBadge(open && showGit ? workdir : '', true)
  const tasks = useBackgroundTasks(conversationId)
  const { running: activeTasks, finished: finishedTasks } = partitionTasks(tasks)
  const runningTasks = activeTasks.length
  const [place, setPlace] = useState({ top: 0, right: PANEL_EDGE, width: PANEL_WIDTH })
  const wrapRef = useRef<HTMLDivElement>(null)
  const panelRef = useRef<HTMLDivElement>(null)
  const [busy, setBusy] = useState<GitAction | 'branch' | 'init' | null>(null)
  /** 动作完成后在按钮原位显示几秒结果，代替弹窗/通知（参照 T3 的 inline success）。 */
  const [done, setDone] = useState<string | null>(null)
  useEffect(() => {
    if (!done) return
    const timer = window.setTimeout(() => setDone(null), SUCCESS_VISIBLE_MS)
    return () => window.clearTimeout(timer)
  }, [done])
  const [editors, setEditors] = useState<string[] | null>(null)
  const [selectedOpenTarget, setSelectedOpenTarget] = useState(getRememberedEditor)
  const [branchData, setBranchData] = useState<GitBranchesResult | null>(null)
  const [itemOverrides, setItemOverrides] = useState<Record<string, boolean>>(() => getWorkspaceItemOverrides())
  const show = resolveWorkspaceItems(itemOverrides)
  const allHidden = WORKSPACE_ITEMS.every((id) => !show[id])
  const toggleItem = (id: WorkspaceItemId) => {
    setItemOverrides((prev) => {
      const next = toggleWorkspaceItem(prev, id, !resolveWorkspaceItems(prev)[id])
      rememberWorkspaceItemOverrides(next)
      return next
    })
  }
  const { roster, refresh: refreshRoster } = useSubagentRoster(open ? conversationId : null)
  const { children: delegated } = useDelegationProjection(conversationId, show.subagents)
  const externalSubagents = useExternalSubagentMembers(open && show.subagents ? conversationId : null,
    conversationMessages, externalAgentId, lang === 'zh')

  // 窗口恢复内联布局时，清掉临时浮层状态。
  useLayoutEffect(() => { if (inline) setPopoverOpen(false) }, [inline])
  // 标题栏包含窗口按钮，不能用触发按钮的右缘代替聊天区右缘。
  useLayoutEffect(() => {
    if (!presence.present) return
    const pane = document.querySelector<HTMLElement>('.chat-main-pane')
    const measure = () => {
      const button = wrapRef.current ? settledRect(wrapRef.current) : null
      if (!button) return
      const bounds = pane ? settledRect(pane) : null
      const width = Math.max(0, Math.min(PANEL_WIDTH, window.innerWidth - PANEL_EDGE * 2))
      const right = bounds ? window.innerWidth - bounds.right + PANEL_EDGE : window.innerWidth - button.right
      const top = Math.max(PANEL_EDGE, button.bottom + 6, bounds ? bounds.top + PANEL_EDGE : 0)
      setPlace({ top, right: Math.max(PANEL_EDGE, Math.min(right, window.innerWidth - width - PANEL_EDGE)), width })
    }
    measure()
    const observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(measure) : null
    if (pane) observer?.observe(pane)
    if (wrapRef.current) observer?.observe(wrapRef.current)
    window.addEventListener('resize', measure)
    return () => {
      observer?.disconnect()
      window.removeEventListener('resize', measure)
    }
  }, [presence.present, inline, dockOpen])
  // Install the reserved width before message rows read layout on a conversation switch.
  useInsertionEffect(() => {
    if (!open || !inline) return
    const root = document.documentElement
    root.style.setProperty('--chat-details-inset', `${PANEL_WIDTH + PANEL_GAP}px`)
    return () => { root.style.removeProperty('--chat-details-inset') }
  }, [open, inline])
  // 浮层模式不放遮罩：点面板（含其下拉、对话框）外或按 Esc 关闭，页面其余部分照常可操作。
  useEffect(() => {
    if (!open || inline) return
    const onDown = (event: PointerEvent) => {
      const target = event.target as Element | null
      if (target?.closest?.(`[${PANEL_SCOPE_ATTR}], dialog[open]`) || wrapRef.current?.contains(target)) return
      setPopoverOpen(false)
    }
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || document.querySelector('dialog[open]')) return
      setPopoverOpen(false)
      wrapRef.current?.querySelector<HTMLElement>('button')?.focus({ preventScroll: true })
    }
    document.addEventListener('pointerdown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('pointerdown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [open, inline])

  // 打开浮层时把焦点移进面板，键盘可直接 Tab 操作；内联常驻不抢焦点。
  useEffect(() => {
    if (!open || inline) return
    panelRef.current?.querySelector<HTMLElement>('button:not(:disabled)')?.focus({ preventScroll: true })
  }, [open, inline])

  useEffect(() => {
    if (!open) return
    let cancelled = false
    dockApi.availableEditors().then((ids) => { if (!cancelled) setEditors(ids) }).catch(() => { if (!cancelled) setEditors([]) })
    return () => { cancelled = true }
  }, [open])

  const isRepo = state?.status === 'ready'
  const head = isRepo ? state.head : ''
  // 当前分支变化（含本面板切换、外部 checkout）时重新读取分支与远程，避免列表停在旧数据。
  const loadBranches = useCallback(() => {
    let cancelled = false
    dockApi.gitBranches(workdir).then((result) => {
      if (!cancelled) setBranchData(result)
    }).catch(() => {
      if (!cancelled) setBranchData({ branches: [], remotes: [], remoteBranches: [], defaultBranch: '' })
    })
    return () => { cancelled = true }
  }, [workdir])
  useEffect(() => {
    if (!open || !isRepo) return
    return loadBranches()
  }, [open, isRepo, head, loadBranches])

  const name = projectName || workdir.split(/[\\/]/).filter(Boolean).pop() || workdir
  const editorList = editors ?? []
  const openTargets = [...editorList, 'file-manager']
  const preferred = openTargets.find((id) => id === selectedOpenTarget) ?? editorList[0] ?? 'file-manager'
  const targetName = (id: string) => id === 'file-manager' ? t.workspaceFileManager : EDITOR_LABELS[id] ?? id
  const remotesLoaded = branchData !== null
  const hasRemote = (branchData?.remotes.length ?? 0) > 0
  const quick = resolveGitQuickAction(isRepo ? state : null, hasRemote, Boolean(busy) || !remotesLoaded)
  const menuState = resolveGitMenu(isRepo ? state : null, hasRemote, Boolean(busy) || !remotesLoaded)
  const gitPending = showGit && (!state || (isRepo && !remotesLoaded))
  const syncMeta = isRepo && (state.ahead > 0 || state.behind > 0) ? (
    <span className="inline-flex items-center gap-1.5" title={t.workspaceSyncTitle.replace('{ahead}', String(state.ahead)).replace('{behind}', String(state.behind))}>
      {state.ahead > 0 && <span className="inline-flex items-center"><ArrowUp className="size-3" />{state.ahead}</span>}
      {state.behind > 0 && <span className="inline-flex items-center"><ArrowDown className="size-3" />{state.behind}</span>}
    </span>
  ) : null
  const actionLabel: Record<GitAction, string> = {
    commit: t.workspaceCommit,
    commit_push: t.workspaceCommitPush,
    push: t.workspacePush,
    pull: t.workspacePull,
    publish: t.workspacePublishRepo,
  }
  const busyLabel: Record<GitAction, string> = {
    commit: t.workspaceCommitting,
    commit_push: t.workspaceCommittingPushing,
    push: t.workspacePushing,
    pull: t.workspacePulling,
    publish: t.workspacePublishing,
  }
  const doneLabel: Record<GitAction, string> = {
    commit: t.workspaceCommitted,
    commit_push: t.workspaceCommittedPushed,
    push: t.workspacePushed,
    pull: t.workspacePulled,
    publish: t.workspacePublished,
  }
  const hintLabel: Record<GitHint, string> = {
    busy: '',
    unavailable: t.workspaceHintUnavailable,
    detached: t.workspaceHintDetached,
    noRemote: t.workspaceHintNoRemote,
    diverged: t.workspaceHintDiverged,
    upToDate: t.workspaceHintUpToDate,
  }
  /** 行内放得下的短说明，完整原因在悬停提示里。 */
  const hintShort: Record<GitHint, string> = {
    busy: '',
    unavailable: t.workspaceShortUnavailable,
    detached: t.workspaceShortDetached,
    noRemote: t.workspaceShortNoRemote,
    diverged: t.workspaceShortDiverged,
    upToDate: t.workspaceShortUpToDate,
  }

  const run = async (task: () => Promise<unknown>) => {
    try {
      await task()
    } catch (err) {
      notifyError(err instanceof Error ? err.message : String(err))
    }
  }

  const openInTarget = (target: string) => {
    void run(async () => {
      if (target === 'file-manager') await dockApi.fsOpenPath(workdir, '', 'open')
      else await dockApi.openInEditor(workdir, target)
      rememberEditor(target)
      setSelectedOpenTarget(target)
    })
  }

  const pickBranch = (pick: BranchPick) => {
    if (busy) return
    setBusy('branch')
    void run(async () => {
      const result = pick.kind === 'create'
        ? await dockApi.gitCreateBranch(workdir, pick.name)
        : await dockApi.gitSwitchBranch(workdir, pick.name)
      applyMutationState(result.state)
      if (!result.ok) throw new Error(result.message)
    }).finally(() => {
      setBusy(null)
      loadBranches()
    })
  }

  const initRepo = async () => {
    if (busy) return
    setBusy('init')
    await run(async () => {
      const result = await dockApi.gitInit(workdir)
      applyMutationState(result.state)
      if (!result.ok) throw new Error(result.message)
      loadBranches()
    })
    setBusy(null)
  }

  const gitAction = async (action: GitAction) => {
    if (busy) return
    // 发布需要先填仓库名：展开就地表单，不弹窗。
    if (action === 'publish') {
      setPublishing(true)
      return
    }
    setBusy(action)
    setDone(null)
    await run(async () => {
      if (action === 'pull') {
        const pulled = await dockApi.gitPull(workdir)
        applyMutationState(pulled.state)
        if (!pulled.ok) throw new Error(pulled.message)
      } else {
        if (action !== 'push') {
          const entries = isRepo ? state.entries : []
          const staged = await dockApi.gitStageAll(workdir)
          if (!staged.ok) throw new Error(staged.message)
          // 参照 T3：不弹窗，由标题摘要模型按暂存区改动写提交信息；模型不可用时按文件名生成。
          const message = await chatApi.generateCommitMessage(workdir, conversationId)
            .catch(() => defaultCommitMessage(entries))
          const committed = await dockApi.gitCommit(workdir, message)
          applyMutationState(committed.state)
          if (!committed.ok) throw new Error(committed.message)
        }
        if (action !== 'commit') {
          const pushed = await dockApi.gitPush(workdir)
          applyMutationState(pushed.state)
          if (!pushed.ok) throw new Error(pushed.message)
        }
      }
      setDone(doneLabel[action])
      void refresh({ silent: true })
      loadBranches()
    })
    setBusy(null)
  }

  const publishRepository = async (repository: string, isPrivate: boolean) => {
    if (busy) return
    setBusy('publish')
    setDone(null)
    await run(async () => {
      const published = await dockApi.gitPublish(workdir, repository, isPrivate)
      applyMutationState(published.state)
      if (!published.ok) throw new Error(published.message)
      setPublishing(false)
      setDone(doneLabel.publish)
      loadBranches()
    })
    setBusy(null)
  }

  const runningAgents = roster?.agents.filter(agent => agent.status === 'running') ?? []
  const finishedAgents = roster?.agents.filter(agent => agent.status !== 'running') ?? []
  const runningDelegations = delegated.filter(child => isDelegationPending(child.status))
  const finishedDelegations = delegated.filter(child => !isDelegationPending(child.status))
  const runningAgentCount = (roster?.runningCount ?? 0) + runningDelegations.length + externalSubagents.running.length
  const finishedAgentCount = finishedAgents.length + finishedDelegations.length + externalSubagents.finished.length
  const delegatedRow = (child: DelegationChild) => conversationId && <DelegationTaskListRow key={child.taskId}
    child={child} conversationId={conversationId} onOpenConversation={onOpenConversation && (id => {
      setPopoverOpen(false)
      onOpenConversation(id)
    })} />
  const agentRow = (agent: SubagentView) => (
    <div key={agent.id} className="group/agent flex items-center">
      <PanelRow
        icon={<AgentAvatar agentId={agent.id} />}
        title={agent.activity ?? undefined}
        onClick={() => { setPopoverOpen(false); if (conversationId) setSubagentPeek({ agentId: agent.id, title: agent.displayName || agent.id }) }}
      >
        <span className="min-w-0 flex-1 truncate">{agent.displayName || agent.id}</span>
        <AgentStatus state={agent.status} zh={lang === 'zh'} />
      </PanelRow>
      {agent.status === 'running' && conversationId && (
        <IconButton
          label={t.workspaceStopSubagent.replace('{name}', agent.displayName || agent.id)}
          size="sm"
          variant="ghost"
          className="shrink-0 opacity-0 transition-opacity focus-visible:opacity-100 group-hover/agent:opacity-100"
          onClick={() => void run(async () => {
            await subagentsApi.kill({ conversationId, agentId: agent.id, expectedGeneration: agent.generation })
            refreshRoster()
          })}
        >
          <Square size={12} strokeWidth={2} />
        </IconButton>
      )}
    </div>
  )

  const activeWorkCount = runningTasks + runningDelegations.length
  const tasksLabel = activeWorkCount > 0 ? t.chatBgJobsRunning.replace('{n}', String(activeWorkCount)) : t.dockTabTasks

  return (
    <div ref={wrapRef} className="relative shrink-0" data-tauri-drag-region="false">
      <IconButton
        label={activeWorkCount > 0 ? `${t.workspaceMenu} · ${tasksLabel}` : t.workspaceMenu}
        size="sm"
        variant="ghost"
        disabled={readOnly}
        onClick={() => {
          const next = !open
          rememberWorkspacePanelOpen(next)
          if (!inline) setPopoverOpen(next)
          // 展开卡片时让右侧 dock 让位：用户要的是浮层压在对话上，不是再加一条竖栏。
          if (next) onExpandedChange?.(true)
        }}
        aria-expanded={open}
        aria-haspopup="dialog"
        aria-pressed={open && !inline}
        className="relative"
      >
        <SquareMenu size={15} strokeWidth={1.75} />
        {activeWorkCount > 0 && !open && (
          <span aria-hidden className="absolute right-1 top-1 flex size-1.5">
            <span className="absolute inline-flex size-full animate-ping rounded-full bg-emerald-400 opacity-75 motion-reduce:hidden" />
            <span className="relative inline-flex size-1.5 rounded-full bg-emerald-500" />
          </span>
        )}
      </IconButton>

      {presence.present && createPortal(
        <div
          ref={panelRef}
          {...{ [PANEL_SCOPE_ATTR]: '' }}
          className={`kv-menu custom-scrollbar fixed z-40 overflow-y-auto overscroll-contain !rounded-2xl !p-0 ${panelMotion}`}
          style={{
            top: place.top,
            right: place.right,
            width: place.width,
            maxHeight: `max(0px, calc(100vh - ${place.top}px - ${PANEL_EDGE}px))`,
            ['--chat-popover-origin' as string]: 'top right',
          }}
          role={inline ? 'complementary' : 'dialog'}
          aria-label={t.workspaceMenu}
          aria-hidden={presence.closing || undefined}
          {...(readOnly ? { inert: '' } : {})}
          data-inline={inline || undefined}
          data-tauri-drag-region="false"
          onContextMenu={(event) => {
            // 参照 T3：右键面板空白处选择显示哪些项；输入框和选中的文字保留系统菜单。
            const target = event.target as Element
            if (target.closest('input, textarea') || !window.getSelection()?.isCollapsed) return
            event.preventDefault()
            setItemsMenu({ x: event.clientX, y: event.clientY })
          }}
        >
          {itemsMenu && (
            <WorkspaceItemsMenu
              at={itemsMenu}
              lang={lang}
              visible={show}
              onToggle={toggleItem}
              onClose={() => setItemsMenu(null)}
            />
          )}
          {allHidden && (
            <PanelSection>
              <PanelRow
                icon={<SlidersHorizontal className={PANEL_ICON} />}
                onClick={() => {
                  const rect = panelRef.current?.getBoundingClientRect()
                  setItemsMenu({ x: rect?.left ?? 0, y: (rect?.top ?? 0) + 36 })
                }}
              >
                <span className="min-w-0 flex-1 truncate">{t.workspaceCustomize}</span>
              </PanelRow>
            </PanelSection>
          )}
          {((workdir && (show.openIn || show.project)) || (show.environment && environment && showGit)) && <PanelSection>
            {show.project && workdir && <PanelRow
              icon={<Monitor className={PANEL_ICON} />}
              title={workdir}
              trailing={<FolderOpen open className={PANEL_ICON} />}
              onClick={() => void run(() => dockApi.fsOpenPath(workdir, '', 'open'))}
            >
              <span className="min-w-0 flex-1 truncate">{name}</span>
            </PanelRow>}
            {show.openIn && workdir && <SplitRow
              key={`open-in:${conversationId}`}
              icon={<OpenTargetIcon id={preferred} />}
              label={t.workspaceOpenIn.replace('{editor}', targetName(preferred))}
              onPrimary={() => openInTarget(preferred)}
              menuLabel={t.workspaceChooseOpenTarget}
              menu={(close) => openTargets.map((id) => (
                <button key={id} type="button" role="menuitemradio" aria-checked={id === preferred} className={ITEM} onClick={() => { close(); openInTarget(id) }}>
                  <OpenTargetIcon id={id} />
                  <span className="min-w-0 flex-1 truncate">{targetName(id)}</span>
                  {id === preferred && <Check size={13} strokeWidth={2} className="shrink-0 text-neutral-500" />}
                </button>
              ))}
            />}
            {show.environment && environment && showGit && (
              <SplitRow
                key={`environment:${conversationId}`}
                icon={environment.worktree ? <FolderGit2 className={PANEL_ICON} /> : <Laptop className={PANEL_ICON} />}
                label={environment.worktree ? t.workspaceEnvWorktree : t.workspaceEnvLocal}
                meta={environment.worktreeBranch ?? (environment.locked ? undefined : t.workspaceEnvChoose)}
                hint={environment.locked ? t.workspaceEnvLocked : undefined}
                disabled={environment.locked}
                menuLabel={t.workspaceItemEnvironment}
                menu={environment.locked ? null : (close) => (
                  <>
                    {[false, true].map((worktree) => (
                      <button
                        key={String(worktree)}
                        type="button"
                        role="menuitemradio"
                        aria-checked={environment.worktree === worktree}
                        className={ITEM}
                        onClick={() => { close(); environment.onChange(worktree) }}
                      >
                        {worktree ? <FolderGit2 size={14} strokeWidth={1.8} className="shrink-0" /> : <Laptop size={14} strokeWidth={1.8} className="shrink-0" />}
                        <span className="min-w-0 flex-1">
                          <span className="block truncate">{worktree ? t.workspaceEnvWorktree : t.workspaceEnvLocal}</span>
                          <span className="block truncate text-[11px] text-neutral-400">{worktree ? t.workspaceEnvWorktreeHint : t.workspaceEnvLocalHint}</span>
                        </span>
                        {environment.worktree === worktree && <Check size={13} strokeWidth={2} className="shrink-0 text-neutral-500" />}
                      </button>
                    ))}
                  </>
                )}
              />
            )}
          </PanelSection>}

          {gitPending && (show.branch || show.gitActions || show.changes) && (
            <PanelSection>
              <div role="status" aria-label={t.dockLoading}>
                <PanelSkeletonRows widths={[72, 120, 96]} />
              </div>
            </PanelSection>
          )}

          {showGit && state && !gitPending && (isRepo ? ((show.branch || show.gitActions || show.changes) &&
            <PanelSection>
              {show.branch && <SplitRow
                key={`branch:${conversationId}`}
                icon={busy === 'branch' ? <Loader2 className={`${PANEL_ICON} animate-spin`} /> : <GitBranch className={PANEL_ICON} />}
                label={state.head || 'HEAD'}
                meta={syncMeta}
                disabled={Boolean(busy)}
                menuLabel={t.dockGitBranchLabel}
                menu={(close) => (
                  <WorkspaceBranchPicker
                    data={branchData}
                    lang={lang}
                    disabled={Boolean(busy)}
                    onPick={(pick) => { close(); pickBranch(pick) }}
                  />
                )}
              />}
              {show.gitActions && <SplitRow
                key={`git-actions:${conversationId}`}
                icon={done ? <Check className={`${PANEL_ICON} !text-emerald-500`} /> : busy && busy !== 'branch' && busy !== 'init' ? <Loader2 className={`${PANEL_ICON} animate-spin`} /> : quick.action === 'publish' ? <Globe className={PANEL_ICON} /> : quick.action === 'pull' ? <CloudDownload className={PANEL_ICON} /> : quick.action === 'commit' ? <GitCommitHorizontal className={PANEL_ICON} /> : <CloudUpload className={PANEL_ICON} />}
                label={done ? <span role="status" aria-live="polite">{done}</span> : busy && busy !== 'branch' && busy !== 'init' ? busyLabel[busy] : actionLabel[quick.action]}
                meta={!done && quick.kind === 'hint' && quick.hint !== 'busy' && !busy ? hintShort[quick.hint] : undefined}
                disabled={Boolean(done) || quick.kind === 'hint'}
                hint={quick.kind === 'hint' ? hintLabel[quick.hint] || undefined : undefined}
                onPrimary={() => { if (quick.kind === 'run') void gitAction(quick.action) }}
                menuLabel={t.workspaceGitOptions}
                menu={(close) => (
                  <>
                    <button type="button" role="menuitem" disabled={!menuState.commit} className={ITEM} onClick={() => { close(); void gitAction('commit') }}>
                      <GitCommitHorizontal size={14} strokeWidth={1.8} className="shrink-0" />
                      <span className="min-w-0 flex-1">{t.workspaceCommit}</span>
                    </button>
                    <button type="button" role="menuitem" disabled={!menuState.commit_push} className={ITEM} onClick={() => { close(); void gitAction('commit_push') }}>
                      <CloudUpload size={14} strokeWidth={1.8} className="shrink-0" />
                      <span className="min-w-0 flex-1">{t.workspaceCommitPush}</span>
                    </button>
                    <button type="button" role="menuitem" disabled={!menuState.push} className={ITEM} onClick={() => { close(); void gitAction('push') }}>
                      <CloudUpload size={14} strokeWidth={1.8} className="shrink-0" />
                      <span className="min-w-0 flex-1">{t.workspacePush}</span>
                    </button>
                    <button type="button" role="menuitem" disabled={!menuState.pull} className={ITEM} onClick={() => { close(); void gitAction('pull') }}>
                      <CloudDownload size={14} strokeWidth={1.8} className="shrink-0" />
                      <span className="min-w-0 flex-1">{t.workspacePull}</span>
                    </button>
                    {menuState.publish && (
                      <button type="button" role="menuitem" className={ITEM} onClick={() => { close(); void gitAction('publish') }}>
                        <Globe size={14} strokeWidth={1.8} className="shrink-0" />
                        <span className="min-w-0 flex-1">{t.workspacePublishRepo}</span>
                      </button>
                    )}
                  </>
                )}
              />}
              {show.gitActions && publishing && (
                <WorkspacePublishForm
                  workdir={workdir}
                  defaultName={(state.repoRoot || workdir).split(/[\\/]/).filter(Boolean).pop() || name}
                  lang={lang}
                  busy={busy === 'publish'}
                  onPublish={(repository, isPrivate) => void publishRepository(repository, isPrivate)}
                  onCancel={() => setPublishing(false)}
                />
              )}
              {show.changes && <PanelRow icon={<FileDiff className={PANEL_ICON} />} onClick={onOpenGitPanel ? () => { setPopoverOpen(false); onOpenGitPanel() } : undefined}>
                <span className="flex min-w-0 flex-1 items-baseline gap-1.5">
                  <span className="shrink-0">{t.workspaceChanges}</span>
                  <span className="min-w-0 truncate font-normal text-neutral-400">
                    {state.entries.length > 0 ? t.workspaceFilesChanged.replace('{n}', String(state.entries.length)) : t.workspaceClean}
                  </span>
                  {diffStat ? (
                    <span key={`${diffStat.additions}:${diffStat.deletions}`} className="chat-motion-pop ml-auto flex shrink-0 gap-2 ps-2 font-mono text-[12px] tabular-nums">
                      <span className={diffStat.additions ? 'text-success' : 'text-neutral-400'}>+{diffStat.additions.toLocaleString()}</span>
                      <span className={diffStat.deletions ? 'text-danger' : 'text-neutral-400'}>-{diffStat.deletions.toLocaleString()}</span>
                    </span>
                  ) : gitLoading || state.entries.length > 0 ? (
                    <span aria-hidden className="kv-skeleton ml-auto h-3 w-14 shrink-0 self-center rounded" />
                  ) : null}
                </span>
              </PanelRow>}
            </PanelSection>
          ) : state.status === 'not_repo' && show.gitActions ? (
            <PanelSection>
              <PanelRow
                icon={busy === 'init' ? <Loader2 className={`${PANEL_ICON} animate-spin`} /> : <GitBranch className={PANEL_ICON} />}
                disabled={Boolean(busy)}
                onClick={() => void initRepo()}
              >
                <span className="min-w-0 flex-1 truncate">{t.dockGitInitRepo}</span>
              </PanelRow>
            </PanelSection>
          ) : null)}

          {conversationId && historyBranches && show.history && <ConversationHistoryBranches
            conversationId={conversationId} lang={lang} active={open} presentation="panel" {...historyBranches}
          />}

          {show.tasks && conversationId && tasks.length > 0 && <PanelSection key={`tasks:${conversationId}`}>
            <div className="flex items-center gap-2 px-2.5 pb-1 pt-1.5 text-[12px] font-medium text-neutral-400">
              <span className="min-w-0 flex-1">{t.chatBgJobs}</span>
              {runningTasks > 0 && <span aria-label={t.chatBgJobsRunning.replace('{n}', String(runningTasks))} className="shrink-0 text-success">{runningTasks}</span>}
              {onOpenTasks && <IconButton label={t.dockTabTasks} variant="ghost" size="sm" onClick={() => { setPopoverOpen(false); onOpenTasks() }}>
                <Activity size={14} />
              </IconButton>}
            </div>
            <div className="custom-scrollbar max-h-[13.5rem] overflow-y-auto">
              {activeTasks.map(task => <WorkspaceTaskRow key={`${task.source}:${task.id}`} task={task} conversationId={conversationId} lang={lang}
                onOpen={onOpenTasks ? () => { setPopoverOpen(false); onOpenTasks() } : undefined} />)}
              {finishedTasks.length > 0 && <details className="group/finished-tasks">
                <summary className={`${ITEM} list-none`}>
                  <ChevronRight size={14} className="shrink-0 transition-transform group-open/finished-tasks:rotate-90" aria-hidden="true" />
                  {t.chatBgFinished} · {finishedTasks.length}
                </summary>
                {finishedTasks.map(task => <WorkspaceTaskRow key={`${task.source}:${task.id}`} task={task} conversationId={conversationId} lang={lang}
                  onOpen={onOpenTasks ? () => { setPopoverOpen(false); onOpenTasks() } : undefined} />)}
              </details>}
            </div>
          </PanelSection>}

          {show.subagents && ((roster?.agents.length ?? 0) + delegated.length + externalSubagents.running.length + externalSubagents.finished.length > 0) && (
            <PanelSection key={`subagents:${conversationId}`}>
              <div className="flex items-center justify-between px-2.5 pb-1 pt-1.5 text-[12px] font-medium text-neutral-400">
                <span>{t.workspaceSubagents}</span>
                {runningAgentCount > 0 && (
                  <span className="inline-flex items-center gap-1.5 font-normal text-success">
                    <span aria-hidden className="size-1.5 animate-pulse rounded-full bg-emerald-500 motion-reduce:animate-none" />
                    {t.workspaceSubagentsRunningShort.replace('{n}', String(runningAgentCount))}
                  </span>
                )}
              </div>
              <div className="custom-scrollbar max-h-[13.5rem] overflow-y-auto">
                {runningAgents.map(agentRow)}
                {runningDelegations.map(delegatedRow)}
                <SharedSubagentGroup members={externalSubagents.running} flat />
                {finishedAgentCount > 0 && <details className="group/finished">
                  <summary className={`${ITEM} list-none`}>
                    <ChevronRight size={14} className="shrink-0 transition-transform group-open/finished:rotate-90" aria-hidden="true" />
                    {t.chatBgFinished} · {finishedAgentCount}
                  </summary>
                  {finishedAgents.map(agentRow)}
                  {finishedDelegations.map(delegatedRow)}
                  <SharedSubagentGroup members={externalSubagents.finished} flat />
                </details>}
              </div>
            </PanelSection>
          )}

          {show.usage && usage && (
            <WorkspaceUsageSection source={usage} active={open} lang={lang} />
          )}
          {show.context && <WorkspaceContextSection contextState={contextState ?? null} lang={lang} />}
        </div>,
        document.body)}
      {subagentPeek && conversationId && (
        <SubagentDialog title={subagentPeek.title} onClose={() => setSubagentPeek(null)}>
          <SubagentSidebar target={{ conversationId, agentId: subagentPeek.agentId }} />
        </SubagentDialog>
      )}
    </div>
  )
}
