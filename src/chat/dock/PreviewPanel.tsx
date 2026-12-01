import { useCallback, useEffect, useRef, useState } from 'react'
import { ExternalLink, RefreshCw, X } from 'lucide-react'
import { ErrorNotice } from '../../components/AppNotice'
import { Button, IconButton } from '../../components/Button'
import { notifyError } from '../../components/appNoticeStore'
import { i18n, type I18n, type Lang } from '../../components/i18n'
import { useTauriEvent } from '../hooks/useTauriEvent'
import { previewApi, type PreviewFrame } from './previewApi'

export function PreviewPanel({ conversationId, lang }: { conversationId: string | null; lang: Lang }) {
  const t = i18n[lang]
  if (!conversationId) return <p className="p-4 text-xs text-neutral-500">{t.dockPreviewEmpty}</p>
  return <PreviewSessions key={conversationId} conversationId={conversationId} t={t} />
}

function PreviewSessions({ conversationId, t }: { conversationId: string; t: I18n }) {
  const [ids, setIds] = useState<string[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [preferred, setPreferred] = useState<string | null>(null)
  const revision = useRef(0)
  const refresh = useCallback(async () => {
    const request = ++revision.current
    try {
      const next = await previewApi.list(conversationId)
      if (request !== revision.current) return
      setIds(next)
      setError(null)
    } catch (cause) {
      if (request === revision.current) setError(String(cause))
    }
  }, [conversationId])

  useTauriEvent(previewApi.subscribe, (event) => {
    if (event.conversationId !== conversationId || event.kind === 'updated') return
    if (event.kind === 'opened') setPreferred(event.id)
    void refresh()
  }, [conversationId, refresh])

  useEffect(() => {
    void refresh()
    return () => { revision.current += 1 }
  }, [refresh])

  const selected = preferred && ids?.includes(preferred) ? preferred : ids?.[0]
  return (
    <section className="custom-scrollbar min-h-0 flex-1 overflow-y-auto p-3" aria-label={t.dockTabPreview}>
      <ErrorNotice message={error} />
      {error && <Button size="sm" variant="ghost" onClick={() => void refresh()}>{t.dockPreviewRetry}</Button>}
      {!error && !ids && <p className="text-xs text-neutral-500" role="status">{t.dockPreviewLoading}</p>}
      {!error && ids?.length === 0 && <p className="text-xs text-neutral-500">{t.dockPreviewEmpty}</p>}
      {ids && ids.length > 1 && (
        <div className="mb-2 flex flex-wrap gap-1" role="group" aria-label={t.dockTabPreview}>
          {[...ids].reverse().map((id, index) => (
            <Button key={id} size="sm" variant={selected === id ? 'default' : 'ghost'}
              aria-pressed={selected === id} onClick={() => setPreferred(id)}>
              {t.dockPreviewNamed.replace('{number}', String(index + 1))}
            </Button>
          ))}
        </div>
      )}
      {selected && <PreviewScreen key={selected} conversationId={conversationId} id={selected} t={t} onClose={refresh} />}
    </section>
  )
}

function PreviewScreen({ conversationId, id, t, onClose }: {
  conversationId: string; id: string; t: I18n; onClose: () => Promise<void>
}) {
  const [frame, setFrame] = useState<PreviewFrame | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [sequence, setSequence] = useState(0)
  const [capturing, setCapturing] = useState(true)
  const [pending, setPending] = useState(false)
  const mounted = useRef(false)
  const refresh = () => setSequence(current => current + 1)

  useTauriEvent(previewApi.subscribe, (event) => {
    if (event.conversationId === conversationId && event.id === id && event.kind === 'updated') refresh()
  }, [conversationId, id])

  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])

  useEffect(() => {
    let current = true
    setCapturing(true)
    const timer = window.setTimeout(() => {
      void previewApi.frame(conversationId, id).then(next => {
        if (!current) return
        setFrame(next)
        setError(null)
      }, (cause: unknown) => {
        if (current) setError(String(cause))
      }).finally(() => { if (current) setCapturing(false) })
    }, 100)
    return () => { current = false; window.clearTimeout(timer) }
  }, [conversationId, id, sequence])

  const control = async (kind: 'focus' | 'close') => {
    setPending(true)
    try {
      await previewApi[kind](conversationId, id)
      if (mounted.current && kind === 'close') await onClose()
    } catch (cause) {
      if (mounted.current) notifyError(String(cause))
    } finally {
      if (mounted.current) setPending(false)
    }
  }

  return (
    <div className="overflow-hidden rounded-lg border border-neutral-500/20">
      <div className="flex items-center gap-1 p-2">
        <div className="min-w-0 flex-1 px-1">
          <p className="truncate text-sm text-foreground" title={frame?.title}>{frame?.title || t.dockTabPreview}</p>
          {frame?.url && <p className="truncate text-xs text-neutral-500" title={frame.url}>{frame.url}</p>}
        </div>
        <IconButton label={t.dockPreviewRefresh} size="sm" variant="ghost" disabled={capturing || pending} onClick={refresh}>
          <RefreshCw size={14} aria-hidden="true" />
        </IconButton>
        <IconButton label={t.dockPreviewShowBrowser} size="sm" variant="ghost" disabled={pending} onClick={() => void control('focus')}>
          <ExternalLink size={14} aria-hidden="true" />
        </IconButton>
        <IconButton label={t.dockPreviewClose} size="sm" variant="ghost" disabled={pending} onClick={() => void control('close')}>
          <X size={14} aria-hidden="true" />
        </IconButton>
      </div>
      <ErrorNotice message={error} />
      {frame ? (
        <img className="block h-auto w-full border-t border-neutral-500/20" alt={t.dockPreviewScreen} src={frame.imageSrc} />
      ) : capturing && <p className="p-2 text-xs text-neutral-500" role="status">{t.dockPreviewLoading}</p>}
    </div>
  )
}
