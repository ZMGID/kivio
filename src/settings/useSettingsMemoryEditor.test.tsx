import { act, renderHook } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import type { ChatMemoryLayerContent, ChatMemoryState } from '../api/tauri'
import { useSettingsMemoryEditor, type SettingsMemoryPort } from './useSettingsMemoryEditor'

function memory(l1: string, l2: string): ChatMemoryState {
  return {
    success: true,
    dir: '/memory',
    l1: { layer: 'l1', content: l1, bytes: l1.length },
    l2: { layer: 'l2', content: l2, bytes: l2.length },
  }
}

function deferred<T>() {
  let resolve!: (value: T) => void
  const promise = new Promise<T>((done) => { resolve = done })
  return { promise, resolve }
}

function port(
  get: SettingsMemoryPort['get'] = vi.fn(async () => memory('base', 'two')),
  save: SettingsMemoryPort['save'] = vi.fn(async (layer: 'l1' | 'l2', content: string) => ({ layer, content, bytes: content.length })),
): SettingsMemoryPort {
  return { get, save, openFolder: async () => ({ success: true, path: '/memory' }) }
}

describe('useSettingsMemoryEditor', () => {
  it('keeps typing made during a save while advancing only the saved baseline', async () => {
    const pending = deferred<ChatMemoryLayerContent>()
    const save = vi.fn(() => pending.promise)
    const memoryPort = port(undefined, save)
    const { result } = renderHook(() => useSettingsMemoryEditor(memoryPort, 'en', true))
    await act(async () => { await Promise.resolve() })
    act(() => result.current.edit('l1', 'submitted'))
    let saving!: Promise<void>
    act(() => { saving = result.current.save('l1') })
    act(() => result.current.edit('l1', 'newer draft'))
    await act(async () => {
      pending.resolve({ layer: 'l1', content: 'submitted', bytes: 9 })
      await saving
    })

    expect(result.current.view.drafts.l1).toBe('newer draft')
    expect(result.current.view.snapshots.l1).toBe('submitted')
  })

  it('refreshes pristine layers and saves dirty layers against their original baseline', async () => {
    const get = vi.fn()
      .mockResolvedValueOnce(memory('old', 'old-two'))
      .mockResolvedValueOnce(memory('remote', 'remote-two'))
    const save = vi.fn(async () => { throw new Error('L1 memory changed on disk. Reload before saving.') })
    const memoryPort = port(get, save)
    const { result } = renderHook(() => useSettingsMemoryEditor(memoryPort, 'en', true))
    await act(async () => { await Promise.resolve() })
    act(() => result.current.edit('l1', 'local'))
    await act(async () => { await result.current.refresh() })

    expect(result.current.view.drafts).toEqual({ l1: 'local', l2: 'remote-two' })
    await act(async () => { await result.current.save('l1') })
    expect(save).toHaveBeenCalledWith('l1', 'local', 'old')
    expect(result.current.view.drafts.l1).toBe('local')
    expect(result.current.view.error).toContain('Reload before saving')
  })

  it('can discard one draft and edit the reloaded memory', async () => {
    const get = vi.fn()
      .mockResolvedValueOnce(memory('old', 'old-two'))
      .mockResolvedValueOnce(memory('remote', 'remote-two'))
    const save = vi.fn(async (_layer: 'l1' | 'l2', content: string) => memory('', content).l2)
    const memoryPort = port(get, save)
    const { result } = renderHook(() => useSettingsMemoryEditor(memoryPort, 'en', true))
    await act(async () => { await Promise.resolve() })
    act(() => {
      result.current.edit('l1', 'first draft')
      result.current.edit('l2', 'second draft')
    })
    await act(async () => { await result.current.refresh('l2') })
    expect(result.current.view.drafts).toEqual({ l1: 'first draft', l2: 'remote-two' })
    act(() => result.current.edit('l2', 'remote-two plus local'))
    await act(async () => { await result.current.save('l2') })
    expect(save).toHaveBeenCalledWith('l2', 'remote-two plus local', 'remote-two')
  })
})
