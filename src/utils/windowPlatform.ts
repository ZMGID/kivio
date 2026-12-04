/** Platform and window capabilities shared by feature shells and native adapters. */
export const isTauriRuntime = () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window

export const isMac =
  typeof navigator !== 'undefined' && /Mac|iPhone|iPad|iPod/i.test(navigator.userAgent)

export const isWindows =
  typeof navigator !== 'undefined' && /Windows/i.test(navigator.userAgent)

export const usesNativeTitlebar = isMac
