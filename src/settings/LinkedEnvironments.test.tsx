import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { LinkedEnvironments } from './LinkedEnvironments'
import { peerSettingsApi } from '../api/tauri'
import { AppNoticeHost } from '../components/AppNotice'

vi.mock('../api/tauri', () => ({
  peerSettingsApi: {
    list: vi.fn(),
    targets: vi.fn(async () => ({ targets: [] })),
    connect: vi.fn(async () => ({ linked: 'target', notified: true })),
    decide: vi.fn(async () => ({})),
    dismiss: vi.fn(), revoke: vi.fn(), invite: vi.fn(),
  },
}))

describe('Linked environments settings', () => {
  it('collects an invitation through a masked field and previews the full incoming task before approval', async () => {
    vi.mocked(peerSettingsApi.list).mockResolvedValue({
      requests: [{ id: 'request', hint: 'Build machine', thread: 'source' }],
      incoming: [{ id: 'link', name: 'Build workspace', paired: true, repeatable_task: null,
        tasks: [{ id: 'task', title: 'Review source', text: 'Read the release metadata.', route: { agent: 'pi', project_id: 'release-project' }, output_schema: { type: 'string' } }] }],
    })
    render(<LinkedEnvironments zh={false} />)
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    expect(await screen.findByText('Read the release metadata.')).toBeVisible()
    expect(screen.getByText('pi')).toBeVisible()
    expect(screen.getByText('release-project')).toBeVisible()
    expect(screen.getByText('Requested JSON result schema')).toBeVisible()
    expect(peerSettingsApi.decide).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Approve and run' }))
    await waitFor(() => expect(peerSettingsApi.decide).toHaveBeenCalledWith('link', 'task', true))
    fireEvent.click(await screen.findByRole('button', { name: 'Enter invitation' }))
    const code = await screen.findByLabelText('Target invitation')
    expect(code).toHaveAttribute('type', 'password')
    fireEvent.change(code, { target: { value: 'test-only-private-invitation' } })
    fireEvent.change(screen.getByLabelText('Local forwarded port'), { target: { value: '30001' } })
    fireEvent.click(screen.getByRole('button', { name: 'Approve connection' }))
    await waitFor(() => expect(peerSettingsApi.connect).toHaveBeenCalledWith('request', 'test-only-private-invitation', 30001))
    expect(await screen.findByText('Connected and notified the requesting conversation')).toBeVisible()
    expect(screen.queryByLabelText('Target invitation')).toBeNull()
  })

  it('retries consecutive list failures without toasts and stops polling when closed', async () => {
    vi.useFakeTimers()
    const list = vi.mocked(peerSettingsApi.list).mockClear()
      .mockRejectedValueOnce(new Error('First network error'))
      .mockRejectedValueOnce(new Error('Second network error'))
      .mockResolvedValue({ incoming: [], requests: [{ id: 'new', hint: 'Recovered request', thread: 'sender' }] })
    try {
      render(<><AppNoticeHost lang="en" /><LinkedEnvironments zh={false} /></>)
      await act(async () => { fireEvent.click(screen.getByRole('button', { name: 'Manage links' })) })
      expect(screen.getByRole('status')).toHaveTextContent('Could not refresh links. Retrying')
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
      expect(screen.getByRole('status')).toHaveTextContent('Could not refresh links. Retrying')
      expect(screen.queryByRole('alert')).not.toBeInTheDocument()
      await act(async () => { await vi.advanceTimersByTimeAsync(3000) })
      expect(screen.getByText('Recovered request')).toBeVisible()
      expect(screen.queryByRole('status')).not.toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: 'Close' }))
      await act(async () => { await vi.advanceTimersByTimeAsync(6000) })
      expect(list).toHaveBeenCalledTimes(3)
    } finally {
      vi.useRealTimers()
    }
  })

  it('ignores a list response from the previous open session', async () => {
    let finish: (value: Awaited<ReturnType<typeof peerSettingsApi.list>>) => void = () => {}
    vi.mocked(peerSettingsApi.list)
      .mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
      .mockResolvedValue({ incoming: [], requests: [{ id: 'current', hint: 'Current request', thread: 'sender' }] })
    render(<LinkedEnvironments zh={false} />)
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    fireEvent.click(screen.getByRole('button', { name: 'Close' }))
    fireEvent.click(screen.getByRole('button', { name: 'Manage links' }))
    expect(await screen.findByText('Current request')).toBeVisible()
    await act(async () => {
      finish({ incoming: [], requests: [{ id: 'stale', hint: 'Stale request', thread: 'sender' }] })
    })
    expect(screen.queryByText('Stale request')).not.toBeInTheDocument()
    expect(screen.getByText('Current request')).toBeVisible()
  })
})
