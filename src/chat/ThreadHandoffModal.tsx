import { useEffect, useState } from 'react'
import { ArrowRightLeft, CheckCircle2, ExternalLink, FolderGit2, Loader2, ShieldAlert, X } from 'lucide-react'
import {
  peerHandoffApi,
  peerLinksApi,
  type PeerHandoffStartResult,
  type PeerHandoffTargetOption,
} from '../api/peerHandoffContracts'
import { ErrorNotice } from '../components/AppNotice'
import { notifyError } from '../components/appNoticeStore'
import { Button, IconButton } from '../components/Button'
import type { Lang } from '../components/i18n'
import {
  getSharedEnvironmentRegistry,
  useEnvironmentRuntimeSnapshot,
} from '../environment-runtime/public/index'
import { Input, Select, TextArea, Toggle } from '../settings/public/controls'
import type { Conversation } from './types'

export function ConversationHandoffBanner({
  conversation,
  lang,
  onJumpToRemoteThread,
  onConversationAdopted,
}: {
  conversation: Pick<
    Conversation,
    'id' | 'moved_to' | 'movedTo' | 'link_origin' | 'linkOrigin'
  > | null
  lang: Lang
  onJumpToRemoteThread?: (environmentId: string, threadId: string) => void
  onConversationAdopted?: (conversationId: string) => void
}) {
  const zh = lang === 'zh'
  const runtimeSnapshot = useEnvironmentRuntimeSnapshot()
  const [switching, setSwitching] = useState(false)
  const [adopting, setAdopting] = useState(false)

  if (!conversation) return null

  const movedTo = conversation.moved_to ?? conversation.movedTo ?? null
  const linkOrigin = conversation.link_origin ?? conversation.linkOrigin ?? null

  const handleOpenOnTargetMachine = async () => {
    if (!movedTo || switching) return
    setSwitching(true)
    try {
      const registry = getSharedEnvironmentRegistry()
      const targetEnvId = movedTo.movedToEnvironmentId
      const existingEntry = runtimeSnapshot.entries.find(
        (entry) => entry.target.environmentId === targetEnvId,
      )
      const existingPhase = runtimeSnapshot.states[targetEnvId]?.phase
      if (!existingEntry || existingPhase === 'blocked') {
        const minted = await peerLinksApi.mintClientPairing({
          environmentId: targetEnvId,
        })
        if (minted.type === 'credential' && minted.urls[0]) {
          await registry.pairDirectEnvironment({
            httpBaseUrl: minted.urls[0],
            pairingCode: minted.credential,
            expectedEnvironmentId: targetEnvId,
          })
        }
      }
      registry.setActiveEnvironment(targetEnvId)
      onJumpToRemoteThread?.(targetEnvId, movedTo.movedToThreadId)
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    } finally {
      setSwitching(false)
    }
  }

  const handleAdopt = async () => {
    if (!conversation.id || adopting) return
    setAdopting(true)
    try {
      await peerHandoffApi.adopt(conversation.id)
      onConversationAdopted?.(conversation.id)
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    } finally {
      setAdopting(false)
    }
  }

  if (movedTo) {
    const destLabel = movedTo.movedToLabel || movedTo.movedToEnvironmentId
    return (
      <div
        data-testid="conversation-moved-banner"
        className="chat-content-inset shrink-0 px-6 pt-2"
      >
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3.5 py-2 text-xs">
          <div className="flex min-w-0 items-center gap-2 text-[var(--text)]">
            <ArrowRightLeft size={14} className="shrink-0 text-[var(--text-muted)]" aria-hidden="true" />
            <span className="truncate">
              {zh
                ? `此对话已迁移至「${destLabel}」，当前副本为只读归档。`
                : `This conversation was handed off to "${destLabel}" and is now read-only here.`}
            </span>
          </div>
          <Button
            size="sm"
            variant="primary"
            disabled={switching}
            data-testid="conversation-jump-moved-btn"
            onClick={() => void handleOpenOnTargetMachine()}
          >
            <ExternalLink size={13} aria-hidden="true" />
            <span>{zh ? '前往目标设备继续' : 'Open on target machine'}</span>
          </Button>
        </div>
      </div>
    )
  }

  if (linkOrigin?.fenced) {
    const srcLabel = linkOrigin.label || linkOrigin.environmentId || linkOrigin.linkId
    return (
      <div
        data-testid="conversation-fenced-banner"
        className="chat-content-inset shrink-0 px-6 pt-2"
      >
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3.5 py-2 text-xs">
          <div className="flex min-w-0 items-center gap-2 text-[var(--text)]">
            <ShieldAlert size={14} className="shrink-0 text-warning" aria-hidden="true" />
            <span className="truncate">
              {zh
                ? `来自「${srcLabel}」的跨机接力对话正在同步确认中。`
                : `Incoming handoff from "${srcLabel}" is fenced pending adoption.`}
            </span>
          </div>
          <Button
            size="sm"
            variant="default"
            disabled={adopting}
            data-testid="conversation-adopt-btn"
            onClick={() => void handleAdopt()}
          >
            <CheckCircle2 size={13} aria-hidden="true" />
            <span>{zh ? '接管此对话' : 'Adopt conversation'}</span>
          </Button>
        </div>
      </div>
    )
  }

  return null
}

export function ThreadHandoffModal({
  open,
  conversationId,
  conversationTitle,
  lang,
  onClose,
  onHandoffCompleted,
}: {
  open: boolean
  conversationId: string | null
  conversationTitle?: string | null
  lang: Lang
  onClose: () => void
  onHandoffCompleted?: (result: PeerHandoffStartResult) => void
}) {
  const zh = lang === 'zh'
  const [targets, setTargets] = useState<PeerHandoffTargetOption[]>([])
  const [loadingOptions, setLoadingOptions] = useState(false)
  const [selectedTargetId, setSelectedTargetId] = useState('')
  const [selectedProjectId, setSelectedProjectId] = useState('')
  const [autoClone, setAutoClone] = useState(false)
  const [destinationParentPath, setDestinationParentPath] = useState('')
  const [resumeOnArrival, setResumeOnArrival] = useState(true)
  const [continuationPrompt, setContinuationPrompt] = useState('')
  const [progress, setProgress] = useState<PeerHandoffStartResult | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [errorMessage, setErrorMessage] = useState<string | null>(null)

  useEffect(() => {
    if (!open || !conversationId) return
    let cancelled = false
    setLoadingOptions(true)
    setErrorMessage(null)
    setProgress(null)

    void peerHandoffApi
      .options(conversationId)
      .then((res) => {
        if (cancelled) return
        const nextTargets = [...res.options]
        setTargets(nextTargets)
        const firstTarget = nextTargets.find((t) => t.eligible) ?? nextTargets[0]
        if (firstTarget) {
          setSelectedTargetId(firstTarget.environmentId)
          const firstProject = firstTarget.projectId ?? firstTarget.projectChoices[0]?.id ?? ''
          setSelectedProjectId(firstProject)
          setAutoClone(!firstProject && firstTarget.canAutoClone)
        }
      })
      .catch((error) => {
        if (!cancelled) {
          setErrorMessage(error instanceof Error ? error.message : String(error))
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingOptions(false)
      })

    let unlisten: (() => void) | null = null
    void peerHandoffApi
      .onChanged((update) => {
        if (cancelled || (update.threadId && update.threadId !== conversationId)) return
        setProgress(update)
        if (update.state === 'departed') {
          setSubmitting(false)
          onHandoffCompleted?.(update)
        } else if (update.state === 'failed') {
          setSubmitting(false)
          if (update.lastError) setErrorMessage(update.lastError)
        }
      })
      .then((fn) => {
        if (cancelled) fn()
        else unlisten = fn
      })

    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [conversationId, onHandoffCompleted, open])

  if (!open || !conversationId) return null

  const currentTarget = targets.find((item) => item.environmentId === selectedTargetId) ?? null
  const matchingProjects = currentTarget?.projectChoices ?? []

  const handleTargetChange = (nextEnvId: string) => {
    setSelectedTargetId(nextEnvId)
    const nextTarget = targets.find((item) => item.environmentId === nextEnvId)
    const firstProj = nextTarget?.projectId ?? nextTarget?.projectChoices[0]?.id ?? ''
    setSelectedProjectId(firstProj)
    setAutoClone(!firstProj && Boolean(nextTarget?.canAutoClone))
  }

  const handleStartHandoff = async () => {
    if (!selectedTargetId || submitting) return
    setSubmitting(true)
    setErrorMessage(null)
    try {
      const started = await peerHandoffApi.start({
        threadId: conversationId,
        environmentId: selectedTargetId,
        projectId: autoClone ? null : selectedProjectId || null,
        autoClone,
        autoCloneParentDir:
          autoClone && destinationParentPath.trim() ? destinationParentPath.trim() : null,
        continuationPrompt: continuationPrompt.trim() || null,
        resumeOnArrival,
      })
      setProgress(started)
      if (started.state === 'departed') {
        setSubmitting(false)
        onHandoffCompleted?.(started)
      } else if (started.state === 'failed') {
        setSubmitting(false)
        if (started.lastError) setErrorMessage(started.lastError)
      }
    } catch (error) {
      setSubmitting(false)
      setErrorMessage(error instanceof Error ? error.message : String(error))
    }
  }

  const handleCancelInFlight = async () => {
    if (!progress) return
    try {
      await peerHandoffApi.cancel(conversationId, progress.handoffId)
      setSubmitting(false)
      setProgress(null)
    } catch (error) {
      notifyError(error instanceof Error ? error.message : String(error))
    }
  }

  const inFlight =
    submitting ||
    (progress !== null && progress.state !== 'departed' && progress.state !== 'failed')

  return (
    <div
      className="kv-modal-backdrop fixed inset-0 z-50 flex items-center justify-center p-4"
      role="dialog"
      aria-modal="true"
      aria-label={zh ? '在另一台设备上继续' : 'Continue on another machine'}
      data-testid="thread-handoff-modal"
      onClick={(event) => {
        if (event.target === event.currentTarget && !inFlight) onClose()
      }}
    >
      <div className="kv-modal w-full max-w-lg rounded-2xl border border-[var(--border)] bg-[var(--bg)] p-5 shadow-xl">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <h2 className="flex items-center gap-2 text-base font-semibold text-[var(--text)]">
              <ArrowRightLeft size={16} aria-hidden="true" />
              <span>{zh ? '在另一台设备上继续' : 'Continue on another machine'}</span>
            </h2>
            {conversationTitle && (
              <p className="mt-0.5 truncate text-xs text-[var(--text-muted)]">
                {conversationTitle}
              </p>
            )}
          </div>
          <IconButton
            size="sm"
            variant="ghost"
            disabled={inFlight}
            label={zh ? '关闭' : 'Close'}
            onClick={onClose}
          >
            <X size={15} aria-hidden="true" />
          </IconButton>
        </div>

        <div className="mt-4 space-y-3.5 text-xs">
          {errorMessage && <ErrorNotice message={errorMessage} />}

          {loadingOptions ? (
            <div className="flex items-center justify-center gap-2 py-6 text-[var(--text-muted)]">
              <Loader2 size={15} className="animate-spin" aria-hidden="true" />
              <span>
                {zh
                  ? '正在检查已互联设备与 Git 仓库…'
                  : 'Checking linked machines & Git repositories…'}
              </span>
            </div>
          ) : targets.length === 0 ? (
            <div className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] p-3.5 text-[var(--text-muted)]">
              {zh
                ? '暂无可用的互联节点。请先在「设置 → 远程与多端互联」中绑定另一台设备或登录 Kivio Link。'
                : 'No linked peer machines available yet. Link another machine in Settings → Remote & Environments first.'}
            </div>
          ) : (
            <>
              <div className="space-y-1">
                <label className="block font-medium text-[var(--text)]">
                  {zh ? '目标设备' : 'Target machine'}
                </label>
                <Select
                  ariaLabel={zh ? '目标设备' : 'Target machine'}
                  value={selectedTargetId}
                  onChange={handleTargetChange}
                  disabled={inFlight}
                  options={targets.map((target) => ({
                    value: target.environmentId,
                    label: `${target.label}${
                      target.status === 'reachable' ? '' : zh ? '（离线）' : ' (Offline)'
                    }`,
                  }))}
                />
              </div>

              {matchingProjects.length > 0 && !autoClone && (
                <div className="space-y-1">
                  <label className="block font-medium text-[var(--text)]">
                    {zh ? '目标端匹配仓库' : 'Matching repository on target'}
                  </label>
                  <Select
                    ariaLabel={zh ? '目标端匹配仓库' : 'Matching repository on target'}
                    value={selectedProjectId}
                    onChange={setSelectedProjectId}
                    disabled={inFlight}
                    options={matchingProjects.map((proj) => ({
                      value: proj.id,
                      label: `${proj.name} (${proj.rootPath})`,
                    }))}
                  />
                </div>
              )}

              {currentTarget?.canAutoClone && (
                <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2.5">
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5 font-medium text-[var(--text)]">
                      <FolderGit2 size={14} aria-hidden="true" />
                      <span>
                        {zh
                          ? '通过 Git Bundle 自动克隆并同步未提交改动'
                          : 'Transfer Git bundle & working tree patch'}
                      </span>
                    </div>
                    <p className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                      {zh
                        ? '当目标设备尚无此仓库时，直接打包完整分支历史与未提交补丁过去'
                        : 'Clones repository from bundle and applies uncommitted changes on arrival'}
                    </p>
                  </div>
                  <Toggle
                    checked={autoClone}
                    onChange={setAutoClone}
                    disabled={inFlight}
                    aria-label={zh ? '自动克隆仓库' : 'Auto-clone repository'}
                  />
                </div>
              )}

              {autoClone && (
                <div className="space-y-1">
                  <label className="block font-medium text-[var(--text)]">
                    {zh ? '目标父目录（可选）' : 'Destination parent directory (optional)'}
                  </label>
                  <Input
                    value={destinationParentPath}
                    onChange={setDestinationParentPath}
                    disabled={inFlight}
                    placeholder={zh ? '例如 ~/workspace' : 'e.g. ~/workspace'}
                  />
                </div>
              )}

              <div className="flex items-center justify-between gap-3 rounded-xl border border-[var(--border)] bg-[var(--theme-surface-soft)] px-3 py-2.5">
                <div className="min-w-0">
                  <div className="font-medium text-[var(--text)]">
                    {zh ? '抵达后立即继续执行' : 'Resume execution on arrival'}
                  </div>
                  <p className="mt-0.5 text-[11px] text-[var(--text-muted)]">
                    {zh
                      ? '迁移完成后自动在目标设备上唤醒下一轮回复'
                      : 'Automatically start a continuation turn once the handoff lands'}
                  </p>
                </div>
                <Toggle
                  checked={resumeOnArrival}
                  onChange={setResumeOnArrival}
                  disabled={inFlight}
                  aria-label={zh ? '抵达后立即继续执行' : 'Resume execution on arrival'}
                />
              </div>

              {resumeOnArrival && (
                <div className="space-y-1">
                  <label className="block font-medium text-[var(--text)]">
                    {zh ? '接力附加指令（可选）' : 'Continuation prompt (optional)'}
                  </label>
                  <TextArea
                    rows={2}
                    value={continuationPrompt}
                    onChange={setContinuationPrompt}
                    disabled={inFlight}
                    placeholder={
                      zh
                        ? '例如：在这台 Linux 工作站上跑完整构建与集成测试…'
                        : 'e.g. Run the full build and integration suite on this workstation…'
                    }
                  />
                </div>
              )}

              {progress && (
                <div
                  data-testid="handoff-progress-box"
                  className="rounded-xl border border-[var(--border)] bg-[var(--theme-surface-muted)] px-3 py-2.5"
                >
                  <div className="flex items-center justify-between font-medium text-[var(--text)]">
                    <span>
                      {zh ? '迁移状态：' : 'Handoff state: '}
                      {progress.state}
                    </span>
                    {progress.branch && (
                      <span className="font-mono text-[11px] text-[var(--text-muted)]">
                        {progress.branch}
                      </span>
                    )}
                  </div>
                </div>
              )}
            </>
          )}
        </div>

        <div className="mt-5 flex items-center justify-end gap-2">
          {inFlight && progress ? (
            <Button size="sm" variant="danger" onClick={() => void handleCancelInFlight()}>
              {zh ? '取消迁移' : 'Cancel handoff'}
            </Button>
          ) : (
            <Button size="sm" variant="ghost" onClick={onClose}>
              {zh ? '关闭' : 'Close'}
            </Button>
          )}
          {targets.length > 0 && (
            <Button
              size="sm"
              variant="primary"
              disabled={!selectedTargetId || inFlight}
              data-testid="thread-handoff-submit-btn"
              onClick={() => void handleStartHandoff()}
            >
              {inFlight && <Loader2 size={13} className="animate-spin" aria-hidden="true" />}
              <span>{zh ? '开始迁移并接力' : 'Hand off conversation'}</span>
            </Button>
          )}
        </div>
      </div>
    </div>
  )
}
