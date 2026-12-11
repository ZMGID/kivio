/**
 * Rewrites Codex Markdown directives (`:codex-file-citation`, `:codex-followup`,
 * `::artifact-template` / `:::artifact-template`) outside fenced code blocks and
 * inline code spans into Kivio's native Markdown links so file citations open in
 * the dock viewer and follow-up chips trigger `onSendPrompt`.
 */

const DIRECTIVE_MARKER_RE = /:codex-(?:file-citation|followup)|:{2,3}artifact-template/
const FOLLOWUP_URL_PREFIX = 'https://kivio.local/__kivio-followup?prompt='

function parseDirectiveAttributes(raw: string): Record<string, string> {
  const attrs: Record<string, string> = {}
  const attrRe = /([a-zA-Z_][\w-]*)\s*=\s*(?:"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)'|([^\s}]+))/g
  let match: RegExpExecArray | null
  while ((match = attrRe.exec(raw)) !== null) {
    const key = match[1]
    const value = match[2] !== undefined
      ? match[2].replace(/\\(["\\])/g, '$1')
      : match[3] !== undefined
        ? match[3].replace(/\\(['\\])/g, '$1')
        : match[4] ?? ''
    attrs[key] = value
  }
  return attrs
}

export function normalizeCodexFilePath(rawPath: string): string {
  let path = rawPath.trim()
  if (/^sandbox:\/\//i.test(path)) {
    path = `/${path.slice('sandbox://'.length).replace(/^\/+/, '')}`
  } else if (/^sandbox:\//i.test(path)) {
    path = path.slice('sandbox:'.length)
  } else if (/^file:\/\//i.test(path)) {
    try {
      const url = new URL(path)
      if (!url.hostname || url.hostname === 'localhost') {
        path = decodeURIComponent(url.pathname)
      }
    } catch {
      path = path.replace(/^file:\/\//i, '')
    }
  }
  return path.replace(/^\/(?=[a-z]:[\\/])/i, '')
}

function stripPathQueryAndHash(path: string): string {
  return path.replace(/[?#].*$/, '')
}

function fileBasename(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '')
  const slash = Math.max(trimmed.lastIndexOf('/'), trimmed.lastIndexOf('\\'))
  return slash >= 0 ? trimmed.slice(slash + 1) : trimmed
}

function escapeMarkdownLinkLabel(text: string): string {
  return text.replace(/([\\[\]])/g, '\\$1')
}

function formatFileCitationLink(labelOverride: string | undefined, rawAttrs: string): string | null {
  const attrs = parseDirectiveAttributes(rawAttrs)
  const rawPath = attrs.path || attrs.file || attrs.file_path
  if (!rawPath) return null
  const normalizedPath = stripPathQueryAndHash(normalizeCodexFilePath(rawPath))
  if (!normalizedPath) return null

  const start = attrs.line_range_start || attrs.line || attrs.start_line
  const end = attrs.line_range_end || attrs.end_line
  const startNum = start && /^\d+$/.test(start) ? Number(start) : undefined
  const endNum = end && /^\d+$/.test(end) ? Number(end) : undefined

  const lineSuffix = startNum !== undefined
    ? (endNum !== undefined && endNum > startNum ? `:${startNum}-${endNum}` : `:${startNum}`)
    : ''
  const targetWithLine = startNum !== undefined ? `${normalizedPath}#L${startNum}` : normalizedPath
  const baseLabel = (labelOverride?.trim() || attrs.display_name?.trim() || fileBasename(normalizedPath) || normalizedPath)
  const label = labelOverride?.trim() ? baseLabel : `${baseLabel}${lineSuffix}`

  return `[${escapeMarkdownLinkLabel(label)}](https://kivio.local/__kivio-file?target=${encodeURIComponent(targetWithLine)})`
}

function formatFollowupLink(labelOverride: string | undefined, rawAttrs: string): string | null {
  const attrs = parseDirectiveAttributes(rawAttrs)
  const prompt = (attrs.prompt || attrs.text || labelOverride || '').trim()
  const label = (labelOverride?.trim() || attrs.label?.trim() || prompt).trim()
  if (!prompt || !label) return null
  return `[${escapeMarkdownLinkLabel(label)}](${FOLLOWUP_URL_PREFIX}${encodeURIComponent(prompt)})`
}

/** Find matching `]` supporting backslash escapes (`\]`) and nested `[...]`. */
function findClosingBracket(source: string, openIndex: number): number {
  let depth = 0
  for (let i = openIndex; i < source.length; i += 1) {
    const ch = source[i]
    if (ch === '\\') {
      i += 1
      continue
    }
    if (ch === '[') depth += 1
    else if (ch === ']') {
      depth -= 1
      if (depth === 0) return i
    }
  }
  return -1
}

/** Find matching `}` skipping over quoted strings (`"..."` / `'...'`) and backslash escapes. */
function findClosingBrace(source: string, openIndex: number): number {
  let quote: '"' | "'" | null = null
  for (let i = openIndex + 1; i < source.length; i += 1) {
    const ch = source[i]
    if (quote) {
      if (ch === '\\') {
        i += 1
        continue
      }
      if (ch === quote) quote = null
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      continue
    }
    if (ch === '}') return i
  }
  return -1
}

function rewriteInlineCodexDirectives(segment: string): string {
  if (!segment.includes(':codex-')) return segment
  let out = ''
  let cursor = 0
  while (cursor < segment.length) {
    const nextIdx = segment.indexOf(':codex-', cursor)
    if (nextIdx === -1) {
      out += segment.slice(cursor)
      break
    }
    const kind = segment.startsWith(':codex-file-citation', nextIdx)
      ? 'codex-file-citation'
      : segment.startsWith(':codex-followup', nextIdx)
        ? 'codex-followup'
        : null
    if (!kind) {
      out += segment.slice(cursor, nextIdx + 7)
      cursor = nextIdx + 7
      continue
    }
    let pos = nextIdx + 1 + kind.length
    let label: string | undefined
    if (segment[pos] === '[') {
      const closeBracket = findClosingBracket(segment, pos)
      if (closeBracket === -1) {
        out += segment.slice(cursor, pos)
        cursor = pos
        continue
      }
      label = segment.slice(pos + 1, closeBracket).replace(/\\([\\[\]])/g, '$1')
      pos = closeBracket + 1
    }
    if (segment[pos] !== '{') {
      out += segment.slice(cursor, pos)
      cursor = pos
      continue
    }
    const closeBrace = findClosingBrace(segment, pos)
    if (closeBrace === -1) {
      out += segment.slice(cursor, pos + 1)
      cursor = pos + 1
      continue
    }
    const rawAttrs = segment.slice(pos + 1, closeBrace)
    const replacement = kind === 'codex-file-citation'
      ? formatFileCitationLink(label, rawAttrs)
      : formatFollowupLink(label, rawAttrs)
    out += segment.slice(cursor, nextIdx)
    out += replacement ?? segment.slice(nextIdx, closeBrace + 1)
    cursor = closeBrace + 1
  }
  return out
}

function rewriteLineOutsideInlineCode(line: string): string {
  if (!line.includes(':codex-')) return line
  let result = ''
  let i = 0
  let plainStart = 0
  while (i < line.length) {
    if (line[i] === '`') {
      let tickEnd = i
      while (tickEnd < line.length && line[tickEnd] === '`') tickEnd += 1
      const ticks = line.slice(i, tickEnd)
      const closeIndex = line.indexOf(ticks, tickEnd)
      if (closeIndex !== -1) {
        result += rewriteInlineCodexDirectives(line.slice(plainStart, i))
        result += line.slice(i, closeIndex + ticks.length)
        i = closeIndex + ticks.length
        plainStart = i
        continue
      }
      i = tickEnd
      continue
    }
    i += 1
  }
  result += rewriteInlineCodexDirectives(line.slice(plainStart))
  return result
}

function parseArtifactTemplateLine(line: string): { isContainer: boolean; heading: string } | null {
  const match = /^[ \t]{0,3}(:{2,3})artifact-template/.exec(line)
  if (!match) return null
  const isContainer = match[1].length >= 3
  let pos = match[0].length
  let label: string | undefined
  if (line[pos] === '[') {
    const closeBracket = findClosingBracket(line, pos)
    if (closeBracket === -1) return null
    label = line.slice(pos + 1, closeBracket).replace(/\\([\\[\]])/g, '$1')
    pos = closeBracket + 1
  }
  let attrs: Record<string, string> = {}
  if (line[pos] === '{') {
    const closeBrace = findClosingBrace(line, pos)
    if (closeBrace === -1) return null
    attrs = parseDirectiveAttributes(line.slice(pos + 1, closeBrace))
    pos = closeBrace + 1
  }
  if (!/^[ \t]*$/.test(line.slice(pos))) return null
  const title = (label?.trim() || attrs.title?.trim() || attrs.name?.trim() || '').trim()
  return { isContainer, heading: title ? `**${title}**` : '' }
}

export function normalizeCodexDirectivesForMarkdown(markdown: string): string {
  if (!DIRECTIVE_MARKER_RE.test(markdown)) return markdown
  const lines = markdown.split('\n')
  let activeFence: { char: string; length: number } | null = null
  let artifactContainerDepth = 0
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]
    const fenceMatch = /^[ \t]{0,3}(`{3,}|~{3,})/.exec(line)
    if (fenceMatch) {
      const marker = fenceMatch[1]
      if (!activeFence) {
        activeFence = { char: marker[0], length: marker.length }
      } else if (marker[0] === activeFence.char && marker.length >= activeFence.length && /^[ \t]*$/.test(line.slice(fenceMatch[0].length))) {
        activeFence = null
      }
      continue
    }
    if (activeFence) continue

    const artifactLine = parseArtifactTemplateLine(line)
    if (artifactLine) {
      if (artifactLine.isContainer) artifactContainerDepth += 1
      lines[i] = artifactLine.heading
      continue
    }
    if (artifactContainerDepth > 0 && /^[ \t]{0,3}:::[ \t]*$/.test(line)) {
      artifactContainerDepth -= 1
      lines[i] = ''
      continue
    }

    lines[i] = rewriteLineOutsideInlineCode(line)
  }
  return lines.join('\n')
}

export function decodeCodexFollowupPrompt(url: string): string | null {
  let encoded: string | null = null
  if (url.startsWith(FOLLOWUP_URL_PREFIX)) {
    encoded = url.slice(FOLLOWUP_URL_PREFIX.length)
  } else if (url.startsWith('kivio-followup:?prompt=')) {
    encoded = url.slice('kivio-followup:?prompt='.length)
  }
  if (!encoded) return null
  try {
    const prompt = decodeURIComponent(encoded).trim()
    return prompt || null
  } catch {
    return null
  }
}
