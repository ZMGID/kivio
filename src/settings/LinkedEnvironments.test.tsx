import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { describe, expect, it, vi } from 'vitest'
import { LinkedEnvironments } from './LinkedEnvironments'
import { peerSettingsApi } from '../api/tauri'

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
})
