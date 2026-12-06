import { Fragment, type ReactNode } from 'react'

/** 大小写不敏感拆分：支持完整词组与空格分词多关键词高亮，保留原文大小写。空 query 原样返回。 */
// eslint-disable-next-line react-refresh/only-export-components -- 纯工具函数与高亮组件天然同源，拆文件反而割裂
export function splitHighlightParts(text: string, query: string): Array<{ text: string; match: boolean }> {
  const needle = query.trim()
  if (!text || !needle) return [{ text, match: false }]
  const lowerText = text.toLowerCase()
  const lowerNeedle = needle.toLowerCase()
  if (!lowerNeedle) return [{ text, match: false }]

  const rawTokens = lowerNeedle.split(/\s+/).filter(Boolean)
  const candidates = Array.from(
    new Set(rawTokens.length > 1 ? [lowerNeedle, ...rawTokens] : [lowerNeedle]),
  ).sort((a, b) => b.length - a.length)

  const ranges: Array<[number, number]> = []
  let cursor = 0
  while (cursor < lowerText.length) {
    let bestStart = -1
    let bestLen = 0
    for (const candidate of candidates) {
      if (!candidate) continue
      const idx = lowerText.indexOf(candidate, cursor)
      if (idx < 0) continue
      if (bestStart < 0 || idx < bestStart || (idx === bestStart && candidate.length > bestLen)) {
        bestStart = idx
        bestLen = candidate.length
      }
    }
    if (bestStart < 0 || bestLen <= 0) break
    const end = bestStart + bestLen
    const prev = ranges[ranges.length - 1]
    if (prev && bestStart <= prev[1]) {
      prev[1] = Math.max(prev[1], end)
    } else {
      ranges.push([bestStart, end])
    }
    cursor = end
  }

  if (ranges.length === 0) return [{ text, match: false }]

  const parts: Array<{ text: string; match: boolean }> = []
  let pos = 0
  for (const [start, end] of ranges) {
    if (start > pos) {
      parts.push({ text: text.slice(pos, start), match: false })
    }
    parts.push({ text: text.slice(start, end), match: true })
    pos = end
  }
  if (pos < text.length) {
    parts.push({ text: text.slice(pos), match: false })
  }
  return parts
}

/** 渲染关键字高亮（走语义色 token，兼顾亮暗主题对比度）。 */
export function HighlightText({
  text,
  query,
  className,
}: {
  text: string
  query: string
  className?: string
}): ReactNode {
  const parts = splitHighlightParts(text, query)
  if (parts.length === 1 && !parts[0].match) {
    return className ? <span className={className}>{text}</span> : text
  }
  return (
    <span className={className}>
      {parts.map((part, index) => (
        part.match
          ? (
            <mark
              key={index}
              className="rounded-[3px] bg-warning/25 px-0.5 font-semibold text-foreground ring-1 ring-inset ring-warning/30"
            >
              {part.text}
            </mark>
          )
          : <Fragment key={index}>{part.text}</Fragment>
      ))}
    </span>
  )
}
