const DEFAULT_SCROLL_OWNER: object = {}
const activeScrollers = new Set<object>()
const idleWaiters = new Set<() => void>()

export function isListScrolling(): boolean {
  return activeScrollers.size > 0
}

export function setListScrolling(scrolling: boolean, owner: object = DEFAULT_SCROLL_OWNER): void {
  if (scrolling) {
    activeScrollers.add(owner)
    return
  }
  if (!activeScrollers.delete(owner) || activeScrollers.size > 0) {
    return
  }
  if (idleWaiters.size === 0) return
  const waiters = Array.from(idleWaiters)
  idleWaiters.clear()
  for (const notify of waiters) {
    notify()
  }
}

export function waitUntilScrollIdle(signal?: AbortSignal): Promise<void> {
  if (!isListScrolling()) return Promise.resolve()
  if (signal?.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'))
  return new Promise<void>((resolve, reject) => {
    const onAbort = () => {
      idleWaiters.delete(onIdle)
      reject(new DOMException('Aborted', 'AbortError'))
    }
    const onIdle = () => {
      signal?.removeEventListener('abort', onAbort)
      resolve()
    }
    signal?.addEventListener('abort', onAbort, { once: true })
    idleWaiters.add(onIdle)
  })
}

export function resetScrollIdleForTest(): void {
  activeScrollers.clear()
  const waiters = Array.from(idleWaiters)
  idleWaiters.clear()
  for (const notify of waiters) notify()
}
