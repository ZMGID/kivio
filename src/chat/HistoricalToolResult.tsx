import { Button } from '../components/Button'
import { useT } from '../components/i18n'
import { useDeferredToolResultText } from './deferredToolResult'
import { formatToolResultPreview } from './toolResultPreview'
import type { DeferredToolResult } from './types'

export function HistoricalToolResult({ reference }: { reference: DeferredToolResult }) {
  const t = useT()
  const { result, retry } = useDeferredToolResultText(reference)

  if (!result) return <span role="status">{t.chatLoading}</span>
  if ('text' in result) return <>{formatToolResultPreview(result.text)}</>
  return (
    <div>
      <span role="alert">{result.error}</span>
      <Button variant="ghost" size="sm" onClick={retry}>{t.chatRetry}</Button>
    </div>
  )
}
