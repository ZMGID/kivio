import { useCallback, useEffect, useRef, useState } from 'react'
import { RefreshCw, Smartphone } from 'lucide-react'
import { Button, IconButton } from '../../components/Button'
import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
import { i18n, type I18n, type Lang } from '../../components/i18n'
import { deviceApi, type DeviceInventory, type LocalDevice } from './deviceApi'

function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}

export function DevicePanel({ conversationId, lang }: { conversationId: string | null; lang: Lang }) {
  const t = i18n[lang]
  if (!conversationId) return <p className="p-4 text-xs text-neutral-500">{t.dockDeviceNeedsConversation}</p>
  return <DeviceSession key={conversationId} conversationId={conversationId} t={t} />
}

function DeviceSession({ conversationId, t }: { conversationId: string; t: I18n }) {
  const [inventory, setInventory] = useState<DeviceInventory | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const [pending, setPending] = useState<string | null>(null)
  const request = useRef(0)
  const active = useRef(false)

  const refresh = useCallback(async () => {
    const sequence = ++request.current
    setLoading(true)
    try {
      const current = await deviceApi.list(conversationId)
      if (sequence !== request.current) return
      setInventory(current)
      setError(null)
    } catch (cause) {
      if (sequence === request.current) setError(errorText(cause))
    } finally {
      if (sequence === request.current) setLoading(false)
    }
  }, [conversationId])

  useEffect(() => {
    active.current = true
    const unsubscribe = deviceApi.subscribe((event) => {
      if (event.conversationId === conversationId) void refresh()
    })
    void refresh()
    return () => {
      active.current = false
      request.current += 1
      unsubscribe()
    }
  }, [conversationId, refresh])

  const setOpen = async (device: LocalDevice, open: boolean) => {
    setPending(device.id)
    try {
      await deviceApi[open ? 'open' : 'close'](conversationId, device.id)
      if (active.current) await refresh()
    } catch (cause) {
      if (active.current) notifyError(errorText(cause))
    } finally {
      if (active.current) setPending(null)
    }
  }

  return (
    <section className="custom-scrollbar min-h-0 flex-1 overflow-y-auto p-3" aria-label={t.dockTabDevices}>
      <ErrorNotice message={error} />
      <div className="mb-2 flex items-center justify-between gap-2">
        <span className="text-xs text-neutral-500" role="status">{loading ? t.dockDevicesLoading : ''}</span>
        <IconButton label={t.dockDevicesRefresh} size="sm" variant="ghost" disabled={loading || pending !== null}
          onClick={() => void refresh()}>
          <RefreshCw size={14} aria-hidden="true" />
        </IconButton>
      </div>
      {inventory?.devices.length === 0 && (
        <div className="space-y-2 px-1 py-2 text-xs text-neutral-500">
          <p>{t.dockDevicesEmpty}</p>
          {!inventory.platforms.some(info => info.platform === 'android' && info.available) && <p>{t.dockAndroidSetup}</p>}
          {!inventory.platforms.some(info => info.platform === 'ios' && info.available) && <p>{t.dockIosSetup}</p>}
        </div>
      )}
      <ul className="space-y-2">
        {inventory?.devices.map((device) => {
          const open = inventory.open.includes(device.id)
          const canOpen = device.booted || device.state === 'shutdown'
          return (
            <li key={device.id} className="overflow-hidden rounded-lg border border-neutral-500/20">
              <div className="flex items-center gap-2 p-2">
                <Smartphone size={16} className="shrink-0 text-neutral-500" aria-hidden="true" />
                <div className="min-w-0 flex-1">
                  <div className="truncate text-sm text-foreground" title={device.name}>{device.name}</div>
                  <div className="truncate text-xs text-neutral-500">
                    {device.platform === 'android' ? 'Android' : 'iOS'}
                    {!canOpen && ` · ${t.dockDeviceUnavailable}`}
                  </div>
                </div>
                <Button size="sm" variant="ghost" disabled={pending !== null || (!open && !canOpen)}
                  aria-label={(open ? t.dockDeviceCloseNamed : t.dockDeviceOpenNamed).replace('{name}', device.name)}
                  onClick={() => void setOpen(device, !open)}>
                  {open ? t.dockDeviceClose : t.dockDeviceOpen}
                </Button>
              </div>
              {open && device.booted && <DeviceScreen conversationId={conversationId} device={device} t={t} />}
            </li>
          )
        })}
      </ul>
    </section>
  )
}

function DeviceScreen({ conversationId, device, t }: { conversationId: string; device: LocalDevice; t: I18n }) {
  const [image, setImage] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(true)
  const ticket = useRef(0)
  const capture = useCallback(async () => {
    const next = ++ticket.current
    setLoading(true)
    setError(null)
    try {
      const png = await deviceApi.screenshot(conversationId, device.id)
      if (next === ticket.current) setImage(png)
    } catch (cause) {
      if (next === ticket.current) setError(errorText(cause))
    } finally {
      if (next === ticket.current) setLoading(false)
    }
  }, [conversationId, device.id])
  useEffect(() => {
    void capture()
    return () => { ticket.current += 1 }
  }, [capture])
  return (
    <div className="flex flex-col items-center gap-2 border-t border-neutral-500/20 p-2">
      <ErrorNotice message={error} />
      {image && <img alt={t.dockDevicePicture.replace('{name}', device.name)} src={image} className="max-h-[48vh] max-w-full rounded-md object-contain" />}
      <Button size="sm" variant="ghost" disabled={loading} onClick={() => void capture()}>
        {loading ? t.dockDeviceCapturing : error ? t.dockDeviceRetryCapture : t.dockDeviceRefreshScreen}
      </Button>
    </div>
  )
}
