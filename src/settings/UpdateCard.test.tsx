import { act, render, screen } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, it, vi } from 'vitest'
import type { UpdateInfo } from '../api/tauri'
import { createAppUpdateStore, type SettingsUpdatePort } from './appUpdateStore'
import { UpdateCard } from './UpdateCard'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: unknown) => void
  const promise = new Promise<T>((done, fail) => {
    resolve = done
    reject = fail
  })
  return { promise, resolve, reject }
}

function makePort(overrides: Partial<SettingsUpdatePort> = {}): SettingsUpdatePort {
  return {
    checkUpdate: vi.fn(async () => ({ available: false })),
    onUpdateAvailable: vi.fn(async () => () => {}),
    onUpdateDownloadProgress: vi.fn(async () => () => {}),
    downloadUpdate: vi.fn(async () => '/tmp/kivio-update.dmg'),
    installUpdate: vi.fn(async () => {}),
    openExternal: vi.fn(async () => {}),
    ...overrides,
  }
}

describe('UpdateCard & appUpdateStore', () => {
  it('shows bottom-right available card on page open, dismisses for session, and re-shows on page reopen', async () => {
    const info: UpdateInfo = {
      available: true,
      version: '4.1.0',
      htmlUrl: 'https://github.com/ZMGID/kivio/releases/tag/v4.1.0',
    }
    const port = makePort({
      checkUpdate: vi.fn(async () => info),
    })
    const store = createAppUpdateStore(port)

    render(<UpdateCard lang="zh" store={store} />)
    expect(screen.queryByRole('complementary')).toBeNull()

    await act(async () => {
      store.notifyPageOpened(true)
    })

    expect(screen.getByRole('heading', { name: '可用更新' })).toBeInTheDocument()
    expect(screen.getByText('Kivio v4.1.0 已准备就绪')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: '发行说明' }))
    expect(port.openExternal).toHaveBeenCalledWith('https://github.com/ZMGID/kivio/releases/tag/v4.1.0')

    // 点右上角 × 关闭本次提示
    await userEvent.click(screen.getByRole('button', { name: '关闭更新提示' }))
    act(() => {
      // 跳过退场动画兜底计时
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 260))
    })
    expect(screen.queryByRole('heading', { name: '可用更新' })).toBeNull()

    // 重新打开页面（开启自动检查更新）→ 右下角再次弹出
    await act(async () => {
      store.notifyPageOpened(true)
    })
    expect(screen.getByRole('heading', { name: '可用更新' })).toBeInTheDocument()

    // 关闭自动检查更新开关 → 自动提示隐藏
    act(() => {
      store.syncAutoCheck(false)
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 260))
    })
    expect(screen.queryByRole('heading', { name: '可用更新' })).toBeNull()

    store.dispose()
  })

  it('transitions in-place to downloading progress, supports minimize/reveal, and installs when complete', async () => {
    const downloadDeferred = deferred<string>()
    const installDeferred = deferred<void>()
    let emitProgress: (p: { percent: number; downloadedBytes: number; totalBytes: number }) => void = () => {}

    const port = makePort({
      checkUpdate: vi.fn(async () => ({
        available: true,
        version: '4.2.0',
        htmlUrl: 'https://github.com/ZMGID/kivio/releases/tag/v4.2.0',
      })),
      onUpdateDownloadProgress: vi.fn(async (listener) => {
        emitProgress = listener
        return () => {}
      }),
      downloadUpdate: vi.fn(() => downloadDeferred.promise),
      installUpdate: vi.fn(() => installDeferred.promise),
    })
    const store = createAppUpdateStore(port)

    render(<UpdateCard lang="zh" store={store} />)
    await act(async () => {
      store.notifyPageOpened(true)
    })

    await userEvent.click(screen.getByRole('button', { name: '更新' }))

    expect(screen.getByRole('heading', { name: '下载更新' })).toBeInTheDocument()
    expect(screen.getByText('Kivio v4.2.0 正在下载')).toBeInTheDocument()
    expect(screen.getByText('下载中... 0%')).toBeInTheDocument()

    act(() => {
      emitProgress({ percent: 48, downloadedBytes: 48, totalBytes: 100 })
    })
    expect(screen.getByText('下载中... 48%')).toBeInTheDocument()

    // 点右上角 — 收起卡片，再通过 revealCard 恢复展开
    await userEvent.click(screen.getByRole('button', { name: '收起更新卡片' }))
    await act(async () => {
      await new Promise((r) => setTimeout(r, 260))
    })
    expect(screen.queryByRole('heading', { name: '下载更新' })).toBeNull()

    act(() => {
      store.revealCard()
    })
    expect(screen.getByRole('heading', { name: '下载更新' })).toBeInTheDocument()

    await act(async () => {
      downloadDeferred.resolve('/tmp/kivio-4.2.0.dmg')
      await downloadDeferred.promise
    })
    expect(port.installUpdate).toHaveBeenCalledWith('/tmp/kivio-4.2.0.dmg')
    expect(screen.getByRole('heading', { name: '正在安装更新' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: '重启并更新' })).toBeNull()
    await act(async () => {
      await store.install()
      await store.downloadAndInstall()
    })
    expect(port.installUpdate).toHaveBeenCalledOnce()

    // The native process can fail to launch the installer after download.
    await act(async () => {
      installDeferred.reject(new Error('Installer could not start'))
    })
    expect(screen.getByRole('alert')).toHaveTextContent('Installer could not start')
    expect(screen.getByRole('button', { name: '重启并更新' })).toBeEnabled()

    store.dispose()
  })
})
