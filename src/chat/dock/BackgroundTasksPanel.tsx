// Background tasks 面板：内置 run_command 后台作业 + 外部 CLI（claude）自报的后台任务。
// Running（可停止）/ Finished（可清空）两段，2.5s 轮询；inactive 时停轮询（同兄弟面板惯例）。
import { useEffect, useState } from 'react'
import { ChevronRight, Square, Users } from 'lucide-react'
import { api, type BackgroundTaskInfo, type ThreadWorkflowRun } from '../../api/tauri'
import { ErrorNotice } from '../../components/AppNotice'
import { i18n, type Lang } from '../../components/i18n'
import { IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { formatTaskElapsed, partitionTasks } from '../backgroundTasks'
import { stopBackgroundTask, updateBackgroundTasks, useBackgroundTasks } from '../useBackgroundTasks'
import { SubagentTaskList } from '../AgentHub'
import { useSubagentRoster } from '../useSubagentRoster'
import { SharedSubagentGroup } from '../SharedSubagentGroup'
import { useExternalSubagentMembers } from '../useExternalSubagentMembers'
import type { ChatMessage } from '../types'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { useDelegationProjection } from '../delegation'
import { BackgroundTaskIcon } from './BackgroundTaskIcon'

function TaskGlyph({ kind }: { kind: string }) {
  return <BackgroundTaskIcon kind={kind} size={14} strokeWidth={1.8} className="mt-0.5 shrink-0 text-neutral-400" />
}

type BackgroundTasksPanelProps = {
  active: boolean
  lang: Lang
  /** 面板按对话隔离：只展示当前对话自己的任务。null = 还没有对话（新建未发送）。 */
  conversationId: string | null
  conversationMessages?: readonly ChatMessage[]
  externalAgentId?: string
  onOpenConversation?: (id: string) => void
}

function useThreadWorkflowRuns(conversationId: string | null) {
  const [revision, refresh] = useState(0)
  const [snapshot, setSnapshot] = useState<{ conversationId: string; runs: ThreadWorkflowRun[] }>()
  const [failure, setFailure] = useState<{ conversationId: string; message: string }>()
  useTauriEvent(api.onThreadWorkflowsChanged, id => {
    if (id === conversationId) refresh(current => current + 1)
  }, [conversationId])
  useTauriEvent(api.onAutomationRun, event => {
    if (conversationId && event.kind === 'run_finished' && event.automationId.startsWith('workflow-')) {
      refresh(current => current + 1)
    }
  }, [conversationId])
  useEffect(() => {
    if (!conversationId) return
    let disposed = false
    void api.chatWorkflowRuns(conversationId).then(result => {
      if (disposed) return
      setSnapshot({ conversationId, runs: result.runs })
      setFailure(undefined)
    }).catch(error => {
      if (!disposed) setFailure({ conversationId, message: error instanceof Error ? error.message : String(error) })
    })
    return () => { disposed = true }
  }, [conversationId, revision])
  return {
    runs: snapshot?.conversationId === conversationId ? snapshot.runs : [],
    error: failure?.conversationId === conversationId ? failure.message : null,
  }
}

function ThreadWorkflowRuns({ runs, lang }: { runs: ThreadWorkflowRun[]; lang: Lang }) {
  if (!runs.length) return null
  const zh = lang === 'zh'
  const status = zh
    ? { waiting: '等待中', running: '运行中', succeeded: '已完成', paused: '已暂停', cancelled: '已取消' }
    : { waiting: 'Waiting', running: 'Running', succeeded: 'Completed', paused: 'Paused', cancelled: 'Cancelled' }
  const title = zh ? '会话工作流' : 'Conversation workflows'
  return <section aria-label={title} className="px-1 pb-2">
    <h3 className="py-1.5 text-[12px] font-medium text-neutral-500">{title}</h3>
    <ul className="space-y-1">
      {runs.map(run => <li key={run.id} className="min-w-0 px-2 py-1.5 text-xs">
        <div className="flex items-start justify-between gap-2">
          <span className="min-w-0 break-words" title={run.workflow}>{run.workflow}</span>
          <span className="shrink-0 text-neutral-500">{status[run.status]}</span>
        </div>
        {run.wait && <p className="mt-0.5 whitespace-pre-wrap break-words text-neutral-500">{run.wait.question?.prompt ?? run.wait.name}</p>}
        {run.error && <p className="mt-0.5 whitespace-pre-wrap break-words text-danger">{run.error}</p>}
      </li>)}
    </ul>
  </section>
}

export function BackgroundTasksPanel({ active, lang, conversationId, conversationMessages, externalAgentId, onOpenConversation }: BackgroundTasksPanelProps) {
  const t = i18n[lang]
  const tasks = useBackgroundTasks(conversationId, active)
  const { roster } = useSubagentRoster(active ? conversationId : null)
  const { children } = useDelegationProjection(conversationId, active)
  const workflows = useThreadWorkflowRuns(active ? conversationId : null)
  const externalSubagents = useExternalSubagentMembers(active ? conversationId : null, conversationMessages, externalAgentId, lang === 'zh')
  const hasExternalSubagents = externalSubagents.running.length > 0 || externalSubagents.finished.length > 0

  const { running, finished } = partitionTasks(tasks)

  const stop = async (task: BackgroundTaskInfo) => {
    if (!conversationId) return
    try {
      await stopBackgroundTask(conversationId, task)
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const clearFinished = async () => {
    if (!conversationId) return
    try {
      await api.chatClearFinishedBackgroundTasks(conversationId)
      updateBackgroundTasks(conversationId, (prev) => prev.filter((item) => item.status === 'running'))
    } catch {
      // next poll reflects the real state
    }
  }

  const statusLabel = (status: BackgroundTaskInfo['status']) =>
    status === 'completed'
      ? t.chatBgStatusCompleted
      : status === 'failed'
        ? t.chatBgStatusFailed
        : t.chatBgStatusStopped

  if (tasks.length === 0 && !roster?.agents.length && !children.length && !hasExternalSubagents && !workflows.runs.length && !workflows.error) {
    return (
      <div className="grid flex-1 place-items-center px-6 text-center text-[12px] text-neutral-400 dark:text-neutral-500">
        {t.chatBgEmpty}
      </div>
    )
  }

  return (
    <div className="shrink-0 px-2 py-2">
      <ErrorNotice message={workflows.error} />
      <ThreadWorkflowRuns runs={workflows.runs} lang={lang} />
      {conversationId && <SubagentTaskList key={conversationId} conversationId={conversationId} roster={roster}
        delegated={children} onOpenConversation={onOpenConversation} />}
      {hasExternalSubagents && <section key={`external:${conversationId}`} className="kv-agent-task-list" aria-label={t.workspaceSubagents}>
        <header className="flex items-center gap-2 px-2 py-1.5">
          <Users size={15} aria-hidden="true" />
          <h3 className="min-w-0 flex-1 text-xs font-semibold">{t.workspaceSubagents}</h3>
        </header>
        <SharedSubagentGroup members={externalSubagents.running} flat />
        {externalSubagents.finished.length > 0 && <details className="kv-agent-group group/finished">
          <summary className="kv-agent-list-row list-none">
            <ChevronRight size={14} className="shrink-0 transition-transform group-open/finished:rotate-90" aria-hidden="true" />
            {t.chatBgFinished} · {externalSubagents.finished.length}
          </summary>
          <SharedSubagentGroup members={externalSubagents.finished} flat />
        </details>}
      </section>}
      {running.length > 0 && (
        <div className="px-1 py-1.5 text-[12px] font-medium text-neutral-500">
          {t.chatBgRunning} · {running.length}
        </div>
      )}
      {running.map((task) => (
        <div
          key={task.id}
          className="flex items-start gap-2 rounded-xl px-2 py-2 hover:bg-neutral-100/70"
        >
          <TaskGlyph kind={task.kind} />
          <div className="min-w-0 flex-1">
            <div
              className="truncate font-mono text-[12px] text-neutral-800"
              title={task.title}
            >
              {task.title}
            </div>
            <div className="mt-0.5 truncate text-[11px] text-neutral-400" title={task.summary ?? undefined}>
              {task.pid != null ? `pid ${task.pid} · ` : ''}
              {formatTaskElapsed(task.elapsedSecs)}
              {/* 运行中的 summary 是进度尾巴（子代理的 task_progress：tokens · tools · 最近工具） */}
              {task.summary ? ` · ${task.summary}` : ''}
            </div>
          </div>
          <IconButton
            variant="danger"
            onClick={() => void stop(task)}
            title={t.chatKill}
            label={t.chatKillNamed.replace('{name}', task.title)}
          >
            <Square strokeWidth={2} fill="currentColor" />
          </IconButton>
        </div>
      ))}
      {finished.length > 0 && (
        <div className="flex items-center justify-between px-1 py-1.5">
          <span className="text-[12px] font-medium text-neutral-500">
            {t.chatBgFinished} · {finished.length}
          </span>
          <button
            type="button"
            onClick={() => void clearFinished()}
            className="rounded-md px-1.5 py-0.5 text-[11px] text-neutral-400 hover:bg-neutral-100 hover:text-neutral-600"
          >
            {t.chatBgClear}
          </button>
        </div>
      )}
      {finished.map((task) => (
        <div key={task.id} className="rounded-xl px-2 py-2 opacity-75">
          <div className="flex items-start gap-2">
            <TaskGlyph kind={task.kind} />
            <div className="min-w-0 flex-1">
              <div
                className="truncate font-mono text-[12px] text-neutral-600"
                title={task.title}
              >
                {task.title}
              </div>
              <div
                className="mt-0.5 truncate text-[11px] text-neutral-400"
                title={task.summary ?? undefined}
              >
                {statusLabel(task.status)}
                {task.exitCode != null && task.exitCode !== 0 ? ` · exit ${task.exitCode}` : ''}
                {task.summary ? ` · ${task.summary}` : ''}
              </div>
            </div>
          </div>
        </div>
      ))}
    </div>
  )
}
