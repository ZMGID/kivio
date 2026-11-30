import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { expect, it, vi } from 'vitest'
import {
  externalCliSettingsApi,
  onExternalAgentsUpdated,
  onExternalCliAccountUpdated,
  type DetectedExternalAgent,
} from '../api/externalCliSettings'
import { UsageLimitsPanel } from './UsageLimitsPanel'

vi.mock('../api/externalCliSettings', () => ({
  externalCliSettingsApi: { detectExternalAgents: vi.fn(), getExternalCliAccount: vi.fn(), redeemCodexResetCredit: vi.fn() },
  onExternalAgentsUpdated: vi.fn(async () => () => {}),
  onExternalCliAccountUpdated: vi.fn(async () => () => {}),
}))
vi.mock('../api/settingsCache', () => ({ peekSettings: () => null, subscribeSettings: () => () => {} }))

function agent(id: string, name: string, account: DetectedExternalAgent['capabilities']['account']): DetectedExternalAgent {
  return {
    id, name, available: true, models: [],
    capabilities: {
      steering: 'fallback', followUp: 'fallback', imageInput: 'unavailable',
      rewind: 'fallback', conversationBranch: 'fallback', importHistory: 'unavailable', account,
    },
  }
}

it('keeps usable limits across visits and updates just the affected CLI', async () => {
  const detect = vi.mocked(externalCliSettingsApi.detectExternalAgents)
  detect.mockResolvedValue([
    agent('codex', 'Codex', 'native'),
    agent('antigravity', 'Antigravity CLI', 'native'),
    agent('grok', 'Grok Build', 'native'),
    agent('kimi', 'Kimi', 'native'),
    agent('pi', 'Pi', 'unavailable'),
  ])
  const get = vi.mocked(externalCliSettingsApi.getExternalCliAccount)
  const reset = new Date(Date.now() + 3_600_000).toISOString()
  const windows = {
    codex: [{ name: 'Weekly', usedPercent: 100, resetsAt: null, windowDurationMins: 10080 }],
    antigravity: [{ name: 'Gemini Models · 5h', usedPercent: 22, resetsAt: reset, windowDurationMins: 300 }],
    grok: [{ name: 'Monthly', usedPercent: 0, resetsAt: reset, windowDurationMins: 40320 }],
  }
  let completeAutomatic!: () => void
  const automatic = new Promise<void>(resolve => { completeAutomatic = resolve })
  let initialRead = true
  get.mockImplementation(async (id, _project, mode) => {
    if (id === 'antigravity' && mode === 'refresh') throw new Error('IPC interrupted')
    if (initialRead && mode === 'cached' && id !== 'antigravity') return null
    if (id === 'antigravity' && mode === 'automatic') await automatic
    return {
      agentId: id, account: null, credits: null, unavailable: null, checkedAt: 123,
      windows: id === 'codex' || id === 'antigravity' || id === 'grok' ? windows[id] : [],
      ...(initialRead && mode === 'cached' ? { nextRefreshAt: Date.now() - 1000 } : {}),
      ...(id === 'codex' ? { refreshError: 'timeout' } : id === 'kimi' ? { unavailable: 'Kimi CLI sign-in required' } : {}),
    }
  })
  const firstVisit = render(<UsageLimitsPanel lang="en" />)
  const antigravity = await screen.findByRole('region', { name: 'Antigravity CLI' })
  expect(within(antigravity).getByRole('progressbar', { name: 'Gemini Models · 5h' })).toHaveAttribute('aria-valuenow', '78')
  await waitFor(() => expect(get).toHaveBeenCalledWith('antigravity', null, 'automatic'))
  initialRead = false
  windows.antigravity = [{ ...windows.antigravity[0], usedPercent: 28 }]
  await act(async () => completeAutomatic())
  expect(within(antigravity).getByRole('progressbar', { name: 'Gemini Models · 5h' })).toHaveAttribute('aria-valuenow', '72')

  const codex = await screen.findByRole('region', { name: 'Codex' })
  expect(await within(codex).findByRole('progressbar')).toHaveAttribute('aria-valuenow', '0')
  expect(within(codex).getByText('Refresh failed. Showing the last successful reading.')).toBeInTheDocument()
  expect(within(codex).getByText('Reset time unavailable')).toBeInTheDocument()
  expect(within(antigravity).getByText(/^Resets in /)).toHaveAttribute('datetime', reset)
  const grok = await screen.findByRole('region', { name: 'Grok Build' })
  expect(within(grok).getByRole('progressbar', { name: 'Monthly' })).toHaveAttribute('aria-valuenow', '100')
  await waitFor(() => expect(get.mock.calls.some(([id]) => id === 'kimi')).toBe(true))
  expect(screen.queryByRole('button', { name: 'Filter local CLIs' })).not.toBeInTheDocument()
  expect(get.mock.calls.some(([id]) => id === 'pi')).toBe(false)

  const beforeReopen = get.mock.calls.length
  firstVisit.unmount()
  const secondVisit = render(<UsageLimitsPanel lang="en" />)
  const cached = screen.getByRole('progressbar', { name: 'Gemini Models · 5h' })
  expect(cached).toHaveAttribute('aria-valuenow', '72')
  expect(screen.queryByRole('region', { name: 'Kimi' })).not.toBeInTheDocument()
  expect(screen.queryByText(/Kimi CLI sign-in required/)).not.toBeInTheDocument()
  await act(async () => {})
  expect(detect).toHaveBeenCalledTimes(1)
  expect(get).toHaveBeenCalledTimes(beforeReopen)

  windows.antigravity = [{ ...windows.antigravity[0], usedPercent: 36 }]
  const onUpdate = vi.mocked(onExternalCliAccountUpdated).mock.calls.at(-1)?.[0]
  await act(async () => onUpdate?.('antigravity'))
  expect(cached).toHaveAttribute('aria-valuenow', '64')
  expect(get.mock.calls.slice(beforeReopen).map(([id, , mode]) => [id, mode]))
    .toEqual([['antigravity', 'cached']])

  const refresh = screen.getByRole('button', { name: 'Refresh usage limits' })
  fireEvent.click(refresh)
  await waitFor(() => expect(refresh).toBeEnabled())
  expect(cached).toHaveAttribute('aria-valuenow', '64')
  expect(within(screen.getByRole('region', { name: 'Antigravity CLI' })).getByRole('status'))
    .toHaveTextContent('Refresh failed. Showing the last successful reading.')
  expect(screen.queryByRole('region', { name: 'Kimi' })).not.toBeInTheDocument()
  expect(get.mock.calls.filter(([, , mode]) => mode === 'refresh').map(([id]) => id).sort())
    .toEqual(['antigravity', 'codex', 'grok', 'kimi'])

  const beforeAvailabilityUpdate = get.mock.calls.length
  secondVisit.unmount()
  await act(async () => onUpdate?.('codex'))
  expect(get).toHaveBeenCalledTimes(beforeAvailabilityUpdate)
  const onAvailability = vi.mocked(onExternalAgentsUpdated).mock.calls[0][0]
  await act(async () => onAvailability([agent('codex', 'Codex', 'native')]))
  render(<UsageLimitsPanel lang="en" />)
  expect(screen.getByRole('region', { name: 'Codex' })).toBeInTheDocument()
  expect(screen.queryByRole('region', { name: 'Antigravity CLI' })).not.toBeInTheDocument()
  await act(async () => {})
  expect(detect).toHaveBeenCalledTimes(1)
  expect(get.mock.calls.slice(beforeAvailabilityUpdate)).toEqual([['codex', null, 'cached']])

  const expiresAt = Math.floor((Date.now() + 86_400_000) / 1000)
  const cardDetails = { description: null, resetType: 'codexRateLimits', grantedAt: expiresAt - 172800 }
  get.mockImplementation(async (id, _, mode) => {
    if (id === 'claude') {
      if (mode !== 'refresh') throw new Error('Account service timed out')
      return {
        agentId: id, account: { type: null, email: 'claude@example.test', plan: 'Max' },
        credits: null, checkedAt: 123, unavailable: 'No quota windows returned', windows: [],
      }
    }
    if (id === 'codex') {
      return {
        agentId: id, account: null, credits: { label: 'Credits', balance: '125' }, unavailable: null, checkedAt: 123,
        resetCredits: { availableCount: 2, nextExpiresAt: expiresAt, accountKey: 'fixture-account', cards: [
          { ...cardDetails, id: 'first-card', title: 'Weekly reset', status: 'available', expiresAt },
          { ...cardDetails, id: 'second-card', title: 'Later reset', status: 'available', expiresAt: expiresAt + 86400 },
          { ...cardDetails, id: 'used-card', title: 'Past reset', status: 'redeemed', expiresAt: null },
        ] },
        windows: [],
      }
    }
    return {
      agentId: id, account: null, credits: null, checkedAt: 123,
      unavailable: mode === 'refresh' ? null : 'Kimi CLI sign-in required',
      windows: mode === 'refresh' ? windows.grok : [],
    }
  })
  await act(async () => onAvailability([agent('kimi', 'Kimi', 'native'), agent('claude', 'Claude', 'native')]))
  expect(await screen.findByText(/^Usage limits are unavailable/)).toBeVisible()
  expect(screen.queryByText(/Account service timed out|Kimi CLI sign-in required/)).not.toBeInTheDocument()
  fireEvent.click(screen.getByRole('button', { name: 'Refresh usage limits' }))
  expect(await screen.findByRole('progressbar', { name: 'Monthly' })).toBeVisible()
  const claude = await screen.findByRole('region', { name: 'Claude' })
  expect(within(claude).getByText('claude@example.test')).toBeVisible()
  expect(within(claude).getByText('Max')).toBeVisible()
  expect(within(claude).queryByRole('progressbar')).not.toBeInTheDocument()
  expect(screen.queryByText(/Account service timed out|Kimi CLI sign-in required/)).not.toBeInTheDocument()

  await act(async () => onAvailability([agent('codex', 'Codex', 'native')]))
  fireEvent.click(screen.getByRole('button', { name: 'Refresh usage limits' }))
  const refreshedCodex = await screen.findByRole('region', { name: 'Codex' })
  const ticket = await within(refreshedCodex).findByRole('button', { name: 'Reset cards · 2 available' })
  expect(ticket).toHaveTextContent('2')
  const summary = within(refreshedCodex).getByText(/^Next expires /)
  expect(summary).toHaveAttribute('datetime', new Date(expiresAt * 1000).toISOString())
  expect(summary).not.toHaveTextContent(String(new Date(expiresAt * 1000).getFullYear()))
  expect(within(refreshedCodex).getByText('125')).toBeVisible()
  expect(within(refreshedCodex).queryByRole('progressbar')).not.toBeInTheDocument()
  const redeem = vi.mocked(externalCliSettingsApi.redeemCodexResetCredit)
  redeem.mockResolvedValue({ outcome: 'reset', refreshed: true })
  HTMLDialogElement.prototype.showModal ??= function () { this.open = true }
  HTMLDialogElement.prototype.close ??= function () { this.open = false }
  const confirm = vi.spyOn(window, 'confirm').mockReturnValueOnce(false).mockReturnValueOnce(true)
  try {
    await act(async () => fireEvent.click(ticket))
    expect(redeem).not.toHaveBeenCalled()
    const details = within(screen.getByRole('dialog', { name: 'Reset cards' }))
    const later = within(details.getByRole('region', { name: 'Later reset' }))
    expect(later.getByText(new Date((expiresAt + 86400) * 1000).toLocaleString('en'))).toBeVisible()
    const used = within(details.getByRole('region', { name: 'Past reset' }))
    expect(used.getByText('Used')).toBeVisible()
    expect(used.queryByRole('button', { name: 'Use reset credit' })).not.toBeInTheDocument()
    const useCard = later.getByRole('button', { name: 'Use reset credit' })
    await act(async () => fireEvent.click(useCard))
    expect(redeem).not.toHaveBeenCalled()
    expect(useCard).toBeEnabled()
    await act(async () => fireEvent.click(useCard))
    expect(redeem).toHaveBeenCalledTimes(1)
    expect(redeem).toHaveBeenCalledWith({ accountKey: 'fixture-account', creditId: 'second-card' }, 2)
    expect(details.getByText('Reset credit used.')).toBeVisible()
  } finally {
    confirm.mockRestore()
  }
})

it('renders a compact icon refresh button inside headerActionsHost instead of a dedicated body row', async () => {
  const headerHost = document.createElement('div')
  document.body.appendChild(headerHost)
  const get = vi.mocked(externalCliSettingsApi.getExternalCliAccount)
  get.mockResolvedValue({
    agentId: 'codex', account: null, credits: null, unavailable: null, checkedAt: 123,
    windows: [{ name: 'Weekly', usedPercent: 10, resetsAt: null, windowDurationMins: 10080 }],
  })
  try {
    const { container, unmount } = render(<UsageLimitsPanel lang="en" headerActionsHost={headerHost} />)
    const limitsPage = container.querySelector('.cli-limits-page')!
    expect(within(limitsPage as HTMLElement).queryByRole('button', { name: 'Refresh usage limits' })).not.toBeInTheDocument()
    expect(limitsPage.querySelector('.cli-limits-toolbar')).toBeNull()

    const headerRefresh = within(headerHost).getByRole('button', { name: 'Refresh usage limits' })
    expect(headerRefresh).toHaveClass('kv-icon-btn', 'sm', 'ghost')
    expect(headerRefresh).toHaveTextContent('')

    const callsBefore = get.mock.calls.length
    fireEvent.click(headerRefresh)
    await waitFor(() => expect(get.mock.calls.slice(callsBefore)).toEqual([['codex', null, 'refresh']]))
    await waitFor(() => expect(headerRefresh).toBeEnabled())
    unmount()
  } finally {
    headerHost.remove()
  }
})
