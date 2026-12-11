import { useSyncExternalStore } from 'react'

export interface PeerThreadViewerTarget {
  readonly environmentId: string
  readonly threadId: string
  readonly title?: string
}

let currentViewerTarget: PeerThreadViewerTarget | null = null
const viewerListeners = new Set<() => void>()

function emitViewerChange(): void {
  for (const listener of viewerListeners) {
    listener()
  }
}

export function openPeerThreadViewer(target: PeerThreadViewerTarget): void {
  currentViewerTarget = target
  emitViewerChange()
}

export function closePeerThreadViewer(): void {
  if (!currentViewerTarget) return
  currentViewerTarget = null
  emitViewerChange()
}

export function usePeerThreadViewerTarget(): PeerThreadViewerTarget | null {
  return useSyncExternalStore(
    (listener) => {
      viewerListeners.add(listener)
      return () => {
        viewerListeners.delete(listener)
      }
    },
    () => currentViewerTarget,
    () => null,
  )
}

/**
 * Parses `peer:<environmentId>:<remoteThreadId>` or `peer://<environmentId>/<remoteThreadId>`.
 */
export function parsePeerDelegatedThreadId(rawId: string): PeerThreadViewerTarget | null {
  const trimmed = rawId.trim()
  if (trimmed.startsWith('peer://')) {
    const rest = trimmed.slice('peer://'.length)
    const slashIdx = rest.indexOf('/')
    if (slashIdx <= 0 || slashIdx >= rest.length - 1) return null
    return {
      environmentId: decodeURIComponent(rest.slice(0, slashIdx)),
      threadId: decodeURIComponent(rest.slice(slashIdx + 1)),
    }
  }
  if (trimmed.startsWith('peer:')) {
    const rest = trimmed.slice('peer:'.length)
    const colonIdx = rest.indexOf(':')
    if (colonIdx <= 0 || colonIdx >= rest.length - 1) return null
    return {
      environmentId: rest.slice(0, colonIdx),
      threadId: rest.slice(colonIdx + 1),
    }
  }
  return null
}
