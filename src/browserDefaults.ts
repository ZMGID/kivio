/**
 * Non-HTTPS LAN origins (e.g. `http://192.168.x.x:3773` on mobile browsers) are not
 * Secure Contexts, so `crypto.randomUUID` is missing even though `crypto.getRandomValues`
 * is available. Install a standard RFC 4122 v4 fallback so chat sending and ID generation
 * work identically over LAN HTTP.
 */
export function ensureRandomUuid(target: Crypto | undefined = globalThis.crypto): void {
  if (!target || typeof target.randomUUID === 'function') return
  const randomUUID = (): `${string}-${string}-${string}-${string}-${string}` => {
    const bytes = new Uint8Array(16)
    if (typeof target.getRandomValues === 'function') {
      target.getRandomValues(bytes)
    } else {
      for (let i = 0; i < 16; i += 1) bytes[i] = Math.floor(Math.random() * 256)
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40
    bytes[8] = (bytes[8] & 0x3f) | 0x80
    const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('')
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
  }
  try {
    Object.defineProperty(target, 'randomUUID', {
      configurable: true,
      writable: true,
      value: randomUUID,
    })
  } catch {
    const writableCrypto = target as Crypto & { randomUUID: typeof randomUUID }
    writableCrypto.randomUUID = randomUUID
  }
}

ensureRandomUuid()

function preventNativeContextMenu(event: MouseEvent) {
  // 远程网页浏览器（尤其手机端）保留长按选中文本与粘贴的原生系统菜单。
  if (document.documentElement.dataset.remoteWeb === '1') return
  event.preventDefault()
}

function preventNativeFind(event: KeyboardEvent) {
  if (event.altKey || event.isComposing) return
  const key = event.key.toLowerCase()
  if (key === 'f3' || ((event.ctrlKey || event.metaKey) && (key === 'f' || key === 'g'))) {
    // 只取消浏览器查找，继续传递给阅读器等应用内搜索。
    event.preventDefault()
  }
}

document.addEventListener('contextmenu', preventNativeContextMenu)
window.addEventListener('keydown', preventNativeFind, true)

if (import.meta.hot) import.meta.hot.dispose(() => {
  document.removeEventListener('contextmenu', preventNativeContextMenu)
  window.removeEventListener('keydown', preventNativeFind, true)
})
