import { act, cleanup, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { useGitReview } from './useGitReview'
import type { GitMutationResult, GitRepoState, GitSnapshot, WorkspaceActivityEvent } from '../../api/dockContracts'

const mocks = vi.hoisted(() => ({
  gitSnapshot: vi.fn(),
  listeners: new Map<string, (event: WorkspaceActivityEvent) => void>(),
}))
vi.mock('./api', () => ({ dockApi: mocks }))
vi.mock('./workspaceActivity', () => ({ workspaceActivity: {
  isAvailable: () => true,
  subscribe: (dir: string, listener: (event: WorkspaceActivityEvent) => void) => {
    mocks.listeners.set(dir, listener)
    return () => { mocks.listeners.delete(dir) }
  },
} }))

const state: GitRepoState = {
  status: 'ready', repoRoot: '/a', head: 'main', upstream: null,
  ahead: 0, behind: 0, stashCount: 0, entries: [], error: null,
}
const snapshot: GitSnapshot = { state, diffStat: null }

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((yes) => { resolve = yes })
  return { promise, resolve }
}

beforeEach(() => {
  vi.resetAllMocks()
  mocks.gitSnapshot.mockResolvedValue(snapshot)
})
afterEach(async () => {
  cleanup()
  await act(async () => {})
})

it('reopens the Git tab with its last snapshot while refreshing the latest state', async () => {
  const { result, rerender } = renderHook(({ active }) => useGitReview({ workdir: '/a', active }), { initialProps: { active: false } })
  expect(mocks.gitSnapshot).not.toHaveBeenCalled()
  expect(mocks.listeners.size).toBe(0)
  rerender({ active: true })
  await waitFor(() => expect(result.current.status?.head).toBe('main'))
  expect(mocks.listeners.has('/a')).toBe(true)
  rerender({ active: false })
  await act(async () => {})
  expect(mocks.listeners.size).toBe(0)
  expect(result.current.status?.head).toBe('main')

  const reopened = deferred<GitSnapshot>()
  mocks.gitSnapshot.mockReturnValueOnce(reopened.promise)
  rerender({ active: true })
  expect(result.current.status?.head).toBe('main')
  expect(result.current.statusLoading).toBe(false)
  await act(async () => reopened.resolve({ ...snapshot, state: { ...state, head: 'updated' } }))
  await waitFor(() => expect(result.current.status?.head).toBe('updated'))
  expect(mocks.gitSnapshot).toHaveBeenCalledTimes(2)
})

it('does not lose a refresh arriving as the previous query completes', async () => {
  const first = deferred<GitSnapshot>()
  mocks.gitSnapshot.mockReturnValueOnce(first.promise)
  const { result } = renderHook(() => useGitReview({ workdir: '/a', active: true }))
  await waitFor(() => expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1))
  const nextRefresh = first.promise.then(() => result.current.refresh())
  await act(async () => {
    first.resolve({ ...snapshot, state: { ...state, status: 'not_repo' } })
    await nextRefresh
  })
  expect(result.current.status?.status).toBe('ready')
  expect(result.current.statusLoading).toBe(false)
})

it('isolates late A results across A to B to A navigation', async () => {
  const old = deferred<GitSnapshot>()
  mocks.gitSnapshot.mockReturnValueOnce(old.promise)
  const { result, rerender } = renderHook(({ workdir }) => useGitReview({ workdir, active: true }), { initialProps: { workdir: '/a' } })
  await waitFor(() => expect(mocks.gitSnapshot).toHaveBeenCalledTimes(1))
  rerender({ workdir: '/b' })
  await act(async () => {})
  rerender({ workdir: '/a' })
  await act(async () => {})
  await act(async () => old.resolve({ ...snapshot, state: { ...state, head: 'stale' } }))
  await waitFor(() => expect(result.current.status?.head).toBe('main'))
})

it('ignores a mutation settlement from the previous visit to a workdir', async () => {
  const pending = deferred<GitMutationResult>()
  const { result, rerender } = renderHook(({ workdir }) => useGitReview({ workdir, active: true }), { initialProps: { workdir: '/a' } })
  await waitFor(() => expect(result.current.status?.head).toBe('main'))
  let mutation: Promise<boolean> | undefined
  act(() => { mutation = result.current.runMutation(() => pending.promise) })
  expect(result.current.busy).toBe(true)
  rerender({ workdir: '/b' })
  await act(async () => {})
  rerender({ workdir: '/a' })
  await act(async () => {})
  await act(async () => {
    pending.resolve({ ok: true, state: { ...state, head: 'previous visit' }, stdout: '', stderr: '', message: '' })
    expect(await mutation).toBe(false)
  })
  expect(result.current.status?.head).toBe('main')
  expect(result.current.busy).toBe(false)
})
