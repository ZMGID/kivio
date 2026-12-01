import { invoke, isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

export type LocalDevice = {
  id: string
  name: string
  platform: 'android' | 'ios'
  booted: boolean
  state: string
}

type DeviceChange = { conversationId: string; kind: 'opened' | 'closed' }
type DeviceAction = { kind: 'list' } | { kind: 'open' | 'close' | 'screenshot'; deviceId: string }

export type DeviceInventory = {
  devices: LocalDevice[]
  open: string[]
  platforms: { platform: LocalDevice['platform']; available: boolean }[]
}

function object(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value) ? Object.fromEntries(Object.entries(value)) : {}
}

function array(value: unknown): unknown[] {
  return Array.isArray(value) ? value : []
}

function platform(value: unknown): LocalDevice['platform'] | undefined {
  return value === 'android' || value === 'ios' ? value : undefined
}

async function control(conversationId: string, action: DeviceAction) {
  return object(await invoke('dock_device_control', { conversationId, action }))
}

export const deviceApi = {
  async list(conversationId: string): Promise<DeviceInventory> {
    if (!isTauri()) return { devices: [], open: [], platforms: [] }
    const data = object((await control(conversationId, { kind: 'list' })).data)
    const devices: LocalDevice[] = []
    for (const item of array(data.devices)) {
      const device = object(item)
      const os = platform(device.platform)
      if (typeof device.id === 'string' && typeof device.name === 'string' &&
          typeof device.booted === 'boolean' && typeof device.state === 'string' && os) {
        devices.push({ id: device.id, name: device.name, platform: os, booted: device.booted, state: device.state })
      }
    }
    const open = array(data.open).map(item => object(item).deviceId).filter(id => typeof id === 'string')
    const platforms = array(object(array(data.hosts)[0]).platforms).flatMap(item => {
      const info = object(item)
      const os = platform(info.platform)
      return os && typeof info.available === 'boolean' ? [{ platform: os, available: info.available }] : []
    })
    return { devices, open, platforms }
  },

  async open(conversationId: string, deviceId: string) {
    await control(conversationId, { kind: 'open', deviceId })
  },

  async close(conversationId: string, deviceId: string) {
    await control(conversationId, { kind: 'close', deviceId })
  },

  async screenshot(conversationId: string, deviceId: string): Promise<string> {
    const reply = await control(conversationId, { kind: 'screenshot', deviceId })
    const png = reply.imagePngBase64
    if (typeof png !== 'string' || !png.startsWith('iVBORw0KGgo')) {
      throw new Error('The device did not return a PNG screenshot')
    }
    return `data:image/png;base64,${png}`
  },

  subscribe(changed: (event: DeviceChange) => void) {
    if (!isTauri()) return () => {}
    let active = true
    let unsubscribe: (() => void) | undefined
    void listen<unknown>('dock-device-changed', ({ payload }) => {
      const { conversationId, kind } = object(payload)
      if (active && typeof conversationId === 'string' && (kind === 'opened' || kind === 'closed')) {
        changed({ conversationId, kind })
      }
    }).then(release => {
      if (active) unsubscribe = release
      else release()
    }).catch(() => {})
    return () => { active = false; unsubscribe?.() }
  },
}
