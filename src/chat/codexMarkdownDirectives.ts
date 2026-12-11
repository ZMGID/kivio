/**
 * Rewrites Codex Markdown directives (`:codex-file-citation`, `:codex-followup`,
 * `::artifact-template`) outside fenced code blocks and inline code spans into
 * Kivio's native Markdown links so file citations open in the dock viewer and
 * follow-up chips trigger `onSendPrompt`.
 */

const DIRECTIVE_MARKER_RE = /:codex-(?:file-citation|followup)|::artifact-template/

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
  if (/^sandbox:\//i.test(path)) {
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
  const normalizedPath = normalizeCodexFilePath(rawPath)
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
  return `[${escapeMarkdownLinkLabel(label)}](kivio-followup:?prompt=${encodeURIComponent(prompt)})`
}

const INLINE_DIRECTIVE_RE = /:(codex-file-citation|codex-followup)(?:\[([^\]]*)\])?\{([^}]*)\}/g

function rewritePlainSegment(segment: string): string {
  if (!DIRECTIVE_MARKER_RE.test(segment)) return segment
  let rewritten = segment.replace(INLINE_DIRECTIVE_RE, (full, kind: string, label: string | undefined, attrs: string) => {
    if (kind === 'codex-file-citation') {
      return formatFileCitationLink(label, attrs) ?? full
    }
    if (kind === 'codex-followup') {
      return formatFollowupLink(label, attrs) ?? full
    }
    return full
  })
  rewritten = rewritten.replace(/^::artifact-template(?:\[([^\]]*)\])?\{([^}]*)\}\s*$/gm, (_full, label: string | undefined, attrsRaw: string) => {
    const attrs = parseDirectiveAttributes(attrsRaw)
    const title = (label?.trim() || attrs.title?.trim() || attrs.name?.trim() || '').trim()
    return title ? `**${title}**` : ''
  })
  return rewritten
}

function rewriteLineOutsideInlineCode(line: string): string {
  if (!DIRECTIVE_MARKER_RE.test(line)) return line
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
        result += rewritePlainSegment(line.slice(plainStart, i))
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
  result += rewritePlainSegment(line.slice(plainStart))
  return result
}

export function normalizeCodexDirectivesForMarkdown(markdown: string): string {
  if (!DIRECTIVE_MARKER_RE.test(markdown)) return markdown
  const lines = markdown.split('\n')
  let activeFence: { char: string; length: number } | null = null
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
    lines[i] = rewriteLineOutsideInlineCode(line)
  }
  return lines.join('\n')
}

export function decodeCodexFollowupPrompt(url: string): string | null {
  if (!url.startsWith('kivio-followup:')) return null
  const queryIndex = url.indexOf('?prompt=')
  if (queryIndex === -1) return null
  try {
    const prompt = decodeURIComponent(url.slice(queryIndex + '?prompt='.length)).trim()
    return prompt || null
  } catch {
    return null
  }
}
