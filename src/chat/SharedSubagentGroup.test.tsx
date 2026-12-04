import { act, fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { LangContext } from '../components/i18n'
import { SharedSubagentGroup } from './SharedSubagentGroup'
import type { SharedSubagentMember } from './types'

beforeEach(() => {
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
})

afterEach(() => vi.useRealTimers())

const group = (members: SharedSubagentMember[]) => <LangContext.Provider value="en"><SharedSubagentGroup members={members} /></LangContext.Provider>

it('opens a sole child directly from the row and makes its details keyboard accessible', async () => {
  const user = userEvent.setup()
  const open = vi.fn()
  render(group([{
    id: 'a', provider: 'codex', name: 'Check startup', state: 'running', statusLabel: 'Awaiting input',
    activity: 'Reviewing permissions', task: 'Verify the startup procedure', onOpen: open,
    openLabel: 'Open child conversation Check startup',
  }]))
  const card = screen.getByRole('button', { name: 'Open child conversation Check startup' })
  expect(screen.queryByRole('button', { name: '1 subagent' })).not.toBeInTheDocument()
  expect(within(card).getByTitle('codex')).toBeVisible()
  expect(within(card).getByText('Awaiting input')).toBeVisible()
  await user.click(within(card).getByText('Reviewing permissions'))
  expect(open).toHaveBeenCalledOnce()
  await user.tab()
  const details = screen.getByRole('button', { name: 'View details for Check startup' })
  expect(details).toHaveFocus()
  await user.keyboard('{Enter}')
  const dialog = screen.getByRole('dialog', { name: 'Check startup' })
  expect(within(dialog).getByText('Verify the startup procedure')).toBeVisible()
  await user.click(within(dialog).getByRole('button', { name: 'Close' }))
  expect(details).toHaveFocus()
})

it('updates one collapsible group in place as members finish and stops the elapsed clock', () => {
  vi.useFakeTimers()
  const startedAt = Date.now() - 4000
  const first: SharedSubagentMember = {
    id: 'a', provider: 'claude', name: 'Check startup', state: 'running', startedAt,
    progress: { currentToolIntent: 'Inspecting configuration' },
  }
  const second: SharedSubagentMember = {
    id: 'b', provider: 'opencode', name: 'Check recovery', state: 'failed', startedAt: startedAt + 1000,
    completedAt: startedAt + 2000, error: 'Recovery timed out',
  }
  const { rerender } = render(group([first, second]))
  const toggle = screen.getByRole('button', { name: '2 subagents' })
  expect(toggle).toHaveAttribute('aria-expanded', 'false')
  expect(toggle).toHaveAccessibleDescription('1 running 1 failed')
  expect(within(toggle).getByText('4s')).toBeVisible()
  expect(screen.queryByRole('button', { name: 'Check startup Running' })).not.toBeInTheDocument()
  fireEvent.click(toggle)
  const card = screen.getByRole('button', { name: 'Check startup Running' })
  expect(within(card).getByText('Inspecting configuration')).toBeVisible()
  expect(within(screen.getByRole('button', { name: 'Check recovery Failed' })).getByText('Recovery timed out')).toBeVisible()
  act(() => vi.advanceTimersByTime(1000))
  expect(within(toggle).getByText('5s')).toBeVisible()
  rerender(group([{ ...first, state: 'completed', completedAt: startedAt + 5000, result: 'Startup verified' }, second]))
  expect(toggle).toHaveAttribute('aria-expanded', 'true')
  expect(toggle).toHaveAccessibleDescription('1 completed 1 failed')
  expect(screen.getByRole('button', { name: 'Check startup Completed' })).toBe(card)
  expect(within(card).getByText('Startup verified')).toBeVisible()
  act(() => vi.advanceTimersByTime(5000))
  expect(within(toggle).getByText('5s')).toBeVisible()
})
