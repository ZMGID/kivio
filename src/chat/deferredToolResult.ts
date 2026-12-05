import { useCallback, useEffect, useState } from 'react'
import { chatApi } from './api'
import type { DeferredToolResult } from './types'

// 一次请求在重挂载之间共享（含 StrictMode 的 effect 重放）。缓存的是**原文**：
// 折叠预览自己格式化，完整命令/输出弹窗要逐字原文。
const results = new WeakMap<DeferredToolResult, Promise<string>>()

function readDeferredToolResult(reference: DeferredToolResult): Promise<string> {
  const cached = results.get(reference)
  if (cached) return cached
  const pending = chatApi.getToolResult(reference).catch(error => {
    results.delete(reference)
    throw error
  })
  results.set(reference, pending)
  return pending
}

/**
 * 懒拉历史工具结果原文（不截断）。`HistoricalToolResult` 只取格式化预览，
 * 「完整命令 + 完整输出」弹窗需要原文，两者共用这一次拉取，失败后可重试。
 */
export function useDeferredToolResultText(reference: DeferredToolResult | null | undefined): {
  result?: { text: string } | { error: string }
  retry: () => void
} {
  const [attempt, setAttempt] = useState(0)
  const [result, setResult] = useState<{ text: string } | { error: string }>()
  useEffect(() => {
    if (!reference) {
      setResult(undefined)
      return
    }
    let active = true
    void readDeferredToolResult(reference).then(text => {
      if (active) setResult({ text })
    }, (error: unknown) => {
      if (active) setResult({ error: error instanceof Error ? error.message : String(error) })
    })
    return () => { active = false }
  }, [reference, attempt])
  const retry = useCallback(() => {
    setResult(undefined)
    setAttempt(n => n + 1)
  }, [])
  return { result, retry }
}
