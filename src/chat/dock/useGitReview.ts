import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import type { GitDiffResult, GitMutationResult } from '../../api/dockContracts'
import { dockApi } from './api'
import { useGitSnapshot } from './useGitSnapshot'

type UseGitReviewOptions = {
  workdir: string
  active: boolean
}

export function useGitReview({ workdir, active }: UseGitReviewOptions) {
  const {
    state: status, diffFiles, error, loading: statusLoading,
    applyMutationState, refresh: refreshRepository,
  } = useGitSnapshot(workdir, { includeDiffStat: true, active })
  const fileStats = useMemo(() => new Map(diffFiles.map(file => [file.path, file])), [diffFiles])

  const [fileDiffError, setFileDiffError] = useState('')
  const [mutationError, setMutationError] = useState('')
  const [busy, setBusy] = useState(false)
  const [fileDiff, setFileDiff] = useState<GitDiffResult | null>(null)
  const [fileDiffLoading, setFileDiffLoading] = useState(false)
  const busyRef = useRef(false)
  const workdirEpoch = useRef(0)
  const fileDiffEpoch = useRef(0)
  const mounted = useRef(false)

  useEffect(() => {
    mounted.current = true
    setFileDiff(null)
    setFileDiffLoading(false)
    setFileDiffError('')
    setMutationError('')
    return () => {
      mounted.current = false
      workdirEpoch.current += 1
      fileDiffEpoch.current += 1
    }
  }, [workdir])

  const refresh = useCallback((options?: Parameters<typeof refreshRepository>[0]) => {
    setFileDiffError('')
    return refreshRepository(options)
  }, [refreshRepository])

  /** Prefer the working tree patch, falling back to the branch patch when available. */
  const upstream = status?.upstream
  const selectFileDiff = useCallback(async (path: string | null) => {
    const epoch = ++fileDiffEpoch.current
    setFileDiffError('')
    if (!path) {
      setFileDiff(null)
      setFileDiffLoading(false)
      return
    }
    if (!workdir) return
    setFileDiffLoading(true)
    const [workingTree, branch] = await Promise.allSettled([
      dockApi.gitDiff(workdir, 'working_tree', path),
      upstream ? dockApi.gitDiff(workdir, 'branch', path) : Promise.resolve(null),
    ])
    if (fileDiffEpoch.current !== epoch) return
    const workingResult = workingTree.status === 'fulfilled' ? workingTree.value : null
    const branchResult = branch.status === 'fulfilled' ? branch.value : null
    const picked = workingResult && (workingResult.patch || !branchResult)
      ? workingResult
      : (branchResult ?? workingResult)
    setFileDiff(picked)
    if (!picked) {
      const reason = workingTree.status === 'rejected' ? workingTree.reason : 'diff failed'
      setFileDiffError(reason instanceof Error ? reason.message : String(reason))
    }
    setFileDiffLoading(false)
  }, [workdir, upstream])

  const runMutation = useCallback(async (action: () => Promise<GitMutationResult>): Promise<boolean> => {
    if (busyRef.current) return false
    const epoch = workdirEpoch.current
    busyRef.current = true
    setBusy(true)
    setMutationError('')
    try {
      const result = await action()
      if (!result.ok) throw new Error(result.message || result.stderr || 'git operation failed')
      if (workdirEpoch.current !== epoch) return false
      applyMutationState(result.state)
      return true
    } catch (error) {
      if (workdirEpoch.current === epoch) {
        setMutationError(error instanceof Error ? error.message : String(error))
      }
      throw error
    } finally {
      busyRef.current = false
      if (mounted.current) setBusy(false)
    }
  }, [applyMutationState])

  return {
    status,
    statusLoading,
    viewError: error || fileDiffError,
    mutationError,
    clearMutationError: () => setMutationError(''),
    busy,
    fileDiff,
    fileDiffLoading,
    selectFileDiff,
    fileStats,
    refresh,
    runMutation,
  }
}
