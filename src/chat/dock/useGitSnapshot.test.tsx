import { StrictMode } from 'react'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { useGitSnapshot } from './useGitSnapshot'
import { GitPanel } from './GitPanel'
import type { GitRepoState, GitSnapshot, WorkspaceActivityEvent } from '../../api/dockContracts'

const mocks = vi.hoisted(() => ({
  gitStatus: vi.fn(),
  gitDiffStat: vi.fn(),
  gitStage: vi.fn(),
  gitSnapshot: vi.fn(),
  listeners: new Map<string, Set<(event: WorkspaceActivityEvent) => void>>(),
  subscribe: vi.fn(),
  available: true,
}))

vi.mock('./api', () => ({ dockApi: mocks }))
vi.mock('./workspaceActivity', () => ({
  workspaceActivity: {
    isAvailable: () => mocks.available,
    subscribe: (workdir: string, callback: (event: WorkspaceActivityEvent) => void) => {
      mocks.subscribe(workdir)
      const listeners = mocks.listeners.get(workdir) ?? new Set()
      listeners.add(callback)
      mocks.listeners.set(workdir, listeners)
      return () => {
        listeners.delete(callback)
        if (!listeners.size) mocks.listeners.delete(workdir)
      }
    },
  },
}))

const state: GitRepoState = {
  status: 'ready', repoRoot: '/repo', head: 'main', upstream: null,
  ahead: 0, behind: 0, stashCount: 0, entries: [], error: null,
}
const stat = { filesChanged: 1, additions: 3, deletions: 1, files: [] }

function Branch({ workdir = '/repo' }: { workdir?: string }) {
  const { state } = useGitSnapshot(workdir)
  return <span>{state?.head}</span>
}

function Diff({ workdir = '/repo' }: { workdir?: string }) {
  const { diffStat } = useGitSnapshot(workdir, { includeDiffStat: true })
  return diffStat ? <span>+{diffStat.additions}</span> : null
}

function Badges({ workdir = '/repo' }: { workdir?: string }) {
  return <>
    <Branch workdir={workdir} />
    <Diff workdir={workdir} />
  </>
}

function emit(workdir = '/repo') {
  for (const listener of mocks.listeners.get(workdir) ?? []) {
    listener({ workdir, fs: true, git: false, truncated: false, revision: 1, changedPaths: [] })
  }
}

beforeEach(() => {
  vi.resetAllMocks()
  mocks.available = true
  mocks.gitSnapshot.mockImplementation(async (_workdir: string, includeDiffStat: boolean) => ({
    state, diffStat: includeDiffStat ? stat : null,
  }))
})

afterEach(async () => {
  cleanup()
  await act(async () => {})
  vi.useRealTimers()
})

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

describe('Git badges resource sharing', () => {
  it('shares one refresh when both real consumers mount', async () => {
    render(<StrictMode><Badges /></StrictMode>)
    await screen.findByText('+3')
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    expect(mocks.gitSnapshot).toHaveBeenCalledWith('/repo', true)
    expect(mocks.gitStatus).not.toHaveBeenCalled()
    expect(mocks.gitDiffStat).not.toHaveBeenCalled()
    expect(mocks.subscribe).toHaveBeenCalledTimes(1)
  })

  it('shares one refresh for a workspace event', async () => {
    render(<Badges />)
    await screen.findByText('+3')
    mocks.gitSnapshot.mockClear()
    await act(async () => emit())
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    expect(mocks.gitSnapshot).toHaveBeenCalledWith('/repo', true)
  })

  it('shares one repository read with the Git panel and updates per-file counts when totals match', async () => {
    const entries: GitRepoState['entries'] = ['a.txt', 'b.txt'].map(path => ({
      path, oldPath: null, kind: 'modified', indexStatus: ' ', worktreeStatus: 'M',
      staged: false, conflicted: false, untracked: false,
    }))
    const repo = { ...state, entries }
    const firstStat = {
      filesChanged: 2, additions: 5, deletions: 0,
      files: [{ path: 'a.txt', additions: 2, deletions: 0 }, { path: 'b.txt', additions: 3, deletions: 0 }],
    }
    mocks.gitSnapshot.mockResolvedValue({ state: repo, diffStat: firstStat })
    render(<><Diff /><GitPanel workdir="/repo" active lang="en" /></>)
    await screen.findByRole('button', { name: /a\.txt \+2/ })
    expect(screen.getByText('+5')).toBeVisible()
    expect(mocks.subscribe).toHaveBeenCalledTimes(1)
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    expect(mocks.gitStatus).not.toHaveBeenCalled()
    expect(mocks.gitDiffStat).not.toHaveBeenCalled()

    const nextStat = {
      ...firstStat,
      files: [{ path: 'a.txt', additions: 3, deletions: 0 }, { path: 'b.txt', additions: 2, deletions: 0 }],
    }
    mocks.gitSnapshot.mockResolvedValue({ state: repo, diffStat: nextStat })
    await act(async () => emit())
    expect(screen.getByRole('button', { name: /a\.txt \+3/ })).toBeVisible()
    expect(screen.getByRole('button', { name: /b\.txt \+2/ })).toBeVisible()
    expect(screen.getByText('+5')).toBeVisible()
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)

    mocks.gitSnapshot.mockResolvedValue({ state: repo, diffStat: null })
    await act(async () => emit())
    expect(screen.getByRole('button', { name: /a\.txt \+3/ })).toBeVisible()
    expect(screen.queryByText('+5')).not.toBeInTheDocument()
  })

  it('does not calculate line statistics for a branch-only consumer', async () => {
    render(<Branch workdir="/repo" />)
    await screen.findByText('main')
    expect(mocks.gitDiffStat).not.toHaveBeenCalled()
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    expect(mocks.gitSnapshot).toHaveBeenCalledWith('/repo', false)
  })

  it('serializes bursts during a query and refreshes the final edit', async () => {
    const pending = deferred<GitSnapshot>()
    mocks.gitSnapshot.mockReturnValueOnce(pending.promise)
    render(<Badges />)
    await waitFor(() => expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1))
    await act(async () => {
      emit()
      emit()
      emit()
    })
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    mocks.gitSnapshot.mockResolvedValue({ state, diffStat: { ...stat, additions: 9 } })
    await act(async () => pending.resolve({ state, diffStat: stat }))
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
    expect(screen.getByText('+9')).toBeInTheDocument()
  })

  it('does not let a previous workdir reply overwrite the new one', async () => {
    const pending = deferred<GitSnapshot>()
    mocks.gitSnapshot.mockReturnValueOnce(pending.promise)
    const view = render(<Badges />)
    await waitFor(() => expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1))
    mocks.gitSnapshot.mockResolvedValue({ state: { ...state, head: 'other' }, diffStat: { ...stat, additions: 7 } })
    view.rerender(<Badges workdir="/other" />)
    await screen.findByText('other')
    await act(async () => pending.resolve({ state, diffStat: stat }))
    expect(screen.queryByText('main')).not.toBeInTheDocument()
    expect(screen.getByText('+7')).toBeInTheDocument()
    expect(mocks.listeners.has('/repo')).toBe(false)
  })

  it('shares fallback polling and releases it with the last consumer', async () => {
    vi.useFakeTimers()
    mocks.available = false
    const view = render(<Badges />)
    await act(async () => {})
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    await act(async () => vi.advanceTimersByTime(10_000))
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
    view.unmount()
    await act(async () => {})
    expect(mocks.listeners.size).toBe(0)
    await act(async () => vi.advanceTimersByTime(20_000))
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
  })

  it('adds diff statistics when the diff consumer arrives during a branch query', async () => {
    const pending = deferred<GitSnapshot>()
    mocks.gitSnapshot.mockReturnValueOnce(pending.promise)
    const view = render(<Branch workdir="/repo" />)
    await waitFor(() => expect(mocks.gitSnapshot).toHaveBeenCalledWith('/repo', false))
    view.rerender(<Badges />)
    await act(async () => pending.resolve({ state, diffStat: null }))
    expect(screen.getByText('+3')).toBeInTheDocument()
    expect(mocks.gitSnapshot).toHaveBeenLastCalledWith('/repo', true)
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
  })

  it('reuses cached state for another branch consumer and drops unused diff work', async () => {
    const view = render(<Badges />)
    await screen.findByText('+3')
    view.rerender(<>
      <Branch workdir="/repo" />
      <Branch workdir="/repo" />
    </>)
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1)
    await act(async () => emit())
    expect(mocks.gitSnapshot).toHaveBeenLastCalledWith('/repo', false)
  })

  it('shows the shared read error in the Git panel and recovers when the user refreshes', async () => {
    mocks.gitSnapshot.mockRejectedValueOnce(new Error('unavailable'))
    const view = render(<><Badges /><GitPanel workdir="/repo" active lang="en" /></>)
    expect(await screen.findByText('unavailable')).toBeVisible()
    expect(screen.queryByText('+3')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Refresh' }))
    expect(await screen.findByText('+3')).toBeVisible()
    expect(screen.queryByText('unavailable')).not.toBeInTheDocument()
    view.rerender(<><Badges workdir="" /><GitPanel workdir="" active lang="en" /></>)
    await act(async () => {})
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
    expect(mocks.listeners.size).toBe(0)
    expect(screen.queryByText('+3')).not.toBeInTheDocument()
  })

  it('shares a panel mutation immediately and retires a repository read that started earlier', async () => {
    const pending = deferred<GitSnapshot>()
    const postMutation = deferred<GitSnapshot>()
    const changed: GitRepoState = { ...state, entries: [{
      path: 'a.txt', oldPath: null, kind: 'modified', indexStatus: ' ', worktreeStatus: 'M',
      staged: false, conflicted: false, untracked: false,
    }] }
    const staged: GitRepoState = {
      ...changed, head: 'updated',
      entries: [{ ...changed.entries[0], indexStatus: 'M', worktreeStatus: ' ', staged: true }],
    }
    mocks.gitStage.mockResolvedValue({ ok: true, state: staged, stdout: '', stderr: '', message: '' })
    mocks.gitSnapshot.mockResolvedValueOnce({ state: changed, diffStat: stat })
    mocks.gitSnapshot.mockReturnValueOnce(pending.promise).mockReturnValueOnce(postMutation.promise)
    render(<><Badges /><GitPanel workdir="/repo" active lang="en" /></>)
    const row = await screen.findByRole('button', { name: /a\.txt/ })
    const stageButton = within(row).getByRole('button', { name: 'Stage' })
    await act(async () => emit())
    fireEvent.click(stageButton)
    await waitFor(() => expect(screen.getAllByText('updated')).toHaveLength(2))
    await act(async () => pending.resolve({ state: changed, diffStat: null }))
    expect(screen.getAllByText('updated')).toHaveLength(2)
    await act(async () => postMutation.resolve({ state: staged, diffStat: stat }))
    expect(screen.getByText('+3')).toBeInTheDocument()
    expect(mocks.gitSnapshot).toHaveBeenCalledTimes(3)
  })
})
