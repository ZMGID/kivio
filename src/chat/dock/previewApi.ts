import { invoke, isTauri } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

type PreviewChange = { conversationId: string; id: string; kind: 'opened' | 'updated' | 'closed' }
type PreviewAction = { kind: 'list' } | { kind: 'frame' | 'focus' | 'close'; id: string }

export type PreviewFrame = { title: string; url: string; imageSrc: string }

function control(conversationId: string, action: PreviewAction): Promise<unknown> {
  return invoke('dock_preview_control', { conversationId, action })
}

export const previewApi = {
  async list(conversationId: string): Promise<string[]> {
    if (!isTauri()) return []
    const reply = await control(conversationId, { kind: 'list' })
    if (reply && typeof reply === 'object' && 'kind' in reply && reply.kind === 'sessions' &&
        'ids' in reply && Array.isArray(reply.ids) && reply.ids.every((id): id is string => typeof id === 'string')) {
      return reply.ids
    }
    throw new Error('Unexpected preview session list')
  },

  async frame(conversationId: string, id: string): Promise<PreviewFrame> {
    const reply = await control(conversationId, { kind: 'frame', id })
    if (reply && typeof reply === 'object' && 'kind' in reply && reply.kind === 'frame' && 'frame' in reply) {
      const { frame } = reply
      if (frame && typeof frame === 'object' && 'title' in frame && typeof frame.title === 'string' &&
          'url' in frame && typeof frame.url === 'string' && 'imagePngBase64' in frame &&
          typeof frame.imagePngBase64 === 'string' && frame.imagePngBase64.startsWith('iVBORw0KGgo')) {
        return { title: frame.title, url: frame.url, imageSrc: `data:image/png;base64,${frame.imagePngBase64}` }
      }
    }
    throw new Error('The preview did not return a PNG screenshot')
  },

  async focus(conversationId: string, id: string) {
    await control(conversationId, { kind: 'focus', id })
  },

  async close(conversationId: string, id: string) {
    await control(conversationId, { kind: 'close', id })
  },

  async subscribe(changed: (event: PreviewChange) => void) {
    if (!isTauri()) return () => {}
    return listen<unknown>('dock-preview-changed', ({ payload }) => {
      if (payload && typeof payload === 'object' && 'conversationId' in payload && 'id' in payload && 'kind' in payload) {
        const { conversationId, id, kind } = payload
        if (typeof conversationId === 'string' && typeof id === 'string' &&
            (kind === 'opened' || kind === 'updated' || kind === 'closed')) {
          changed({ conversationId, id, kind })
        }
      }
    })
  },
}
