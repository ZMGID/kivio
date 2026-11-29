import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { DevicePanel } from './DevicePanel'
import { deviceApi, type DeviceInventory, type LocalDevice } from './deviceApi'
import { AppNoticeHost } from '../../components/AppNotice'

vi.mock('./deviceApi', () => ({
  deviceApi: {
    list: vi.fn(), open: vi.fn(), close: vi.fn(), screenshot: vi.fn(),
    subscribe: vi.fn(() => () => {}),
  },
}))

const pixel: LocalDevice = { id: 'emulator-5554', name: 'Pixel', platform: 'android', booted: true, state: 'booted' }
const first = 'data:image/png;base64,first-fixture'
const second = 'data:image/png;base64,second-fixture'

function inventory(open: boolean): DeviceInventory {
  return {
    devices: [pixel],
    open: open ? [pixel.id] : [],
    platforms: [{ platform: 'android', available: true }],
  }
}

beforeEach(() => {
  vi.mocked(deviceApi.list).mockReset()
  vi.mocked(deviceApi.open).mockReset().mockResolvedValue(undefined)
  vi.mocked(deviceApi.close).mockReset().mockResolvedValue(undefined)
  vi.mocked(deviceApi.screenshot).mockReset()
})

describe('Devices dock', () => {
  it('opens a local device, renders and refreshes its screenshot, and detaches it from the conversation', async () => {
    vi.mocked(deviceApi.list).mockResolvedValueOnce(inventory(false))
      .mockResolvedValueOnce(inventory(true)).mockResolvedValue(inventory(false))
    vi.mocked(deviceApi.screenshot).mockResolvedValueOnce(first).mockResolvedValueOnce(second)
    render(<DevicePanel conversationId="conv-first" lang="en" />)

    fireEvent.click(await screen.findByRole('button', { name: 'Open Pixel' }))
    expect(deviceApi.open).toHaveBeenCalledWith('conv-first', pixel.id)
    const image = await screen.findByRole('img', { name: 'Pixel screenshot' })
    expect(image).toHaveAttribute('src', first)

    fireEvent.click(screen.getByRole('button', { name: 'Refresh screen' }))
    await waitFor(() => expect(image).toHaveAttribute('src', second))
    expect(deviceApi.screenshot).toHaveBeenLastCalledWith('conv-first', pixel.id)

    fireEvent.click(screen.getByRole('button', { name: 'Close Pixel' }))
    expect(deviceApi.close).toHaveBeenCalledWith('conv-first', pixel.id)
    await screen.findByRole('button', { name: 'Open Pixel' })
    expect(screen.queryByRole('img')).not.toBeInTheDocument()
  })

  it('discards a screenshot from the previous conversation after switching', async () => {
    vi.mocked(deviceApi.list).mockImplementation(async conversationId => inventory(conversationId === 'conv-first'))
    let finish: (image: string) => void = () => {}
    vi.mocked(deviceApi.screenshot).mockImplementation(() => new Promise(resolve => { finish = resolve }))
    const { rerender } = render(<DevicePanel conversationId="conv-first" lang="en" />)
    await waitFor(() => expect(deviceApi.screenshot).toHaveBeenCalledWith('conv-first', pixel.id))

    rerender(<DevicePanel conversationId="conv-second" lang="en" />)
    await screen.findByRole('button', { name: 'Open Pixel' })
    await act(async () => { finish(first) })
    expect(screen.queryByRole('img')).not.toBeInTheDocument()
  })

  it('reports a failed initial capture, retries, and keeps the last image on a later failure', async () => {
    vi.mocked(deviceApi.list).mockResolvedValue(inventory(true))
    vi.mocked(deviceApi.screenshot).mockRejectedValueOnce(new Error('Initial screenshot failed'))
      .mockResolvedValueOnce(first)
      .mockRejectedValueOnce(new Error('Screen refresh failed'))
      .mockResolvedValueOnce(second)
    render(<><AppNoticeHost lang="en" /><DevicePanel conversationId="conv-first" lang="en" /></>)

    expect(await screen.findByRole('alert')).toHaveTextContent('Initial screenshot failed')
    expect(screen.queryByRole('img')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: 'Retry capture' }))
    const image = await screen.findByRole('img', { name: 'Pixel screenshot' })
    expect(image).toHaveAttribute('src', first)
    expect(screen.queryByRole('alert')).not.toBeInTheDocument()

    fireEvent.click(screen.getByRole('button', { name: 'Refresh screen' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Screen refresh failed')
    expect(image).toHaveAttribute('src', first)
    fireEvent.click(screen.getByRole('button', { name: 'Retry capture' }))
    await waitFor(() => expect(image).toHaveAttribute('src', second))
  })
})
