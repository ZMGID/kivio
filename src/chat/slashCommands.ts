// Pure helpers for the InputBar slash-command popover. Kept framework-free so
// the merge/match logic is unit-testable independently of React.
//
// Three kinds of slash commands coexist in the popover, distinguished by `kind`:
// - 'action' — built-in session actions (/help, /plan, /new ...) dispatched
//   locally on confirmation (onNewChat etc.), never sent as a message.
// - 'skill'  — user skills surfaced as `/name`; selecting one only completes the
//   token (`/name `), and the whole string is sent on Enter. The backend parses
//   the slash trigger and pins the skill (see try_apply_skill_slash_trigger).
// - 'cli'    — external agent CLI slash commands; completes the token and sends
//   on Enter (passthrough to the local CLI runtime).

export type SlashCommandKind = 'action' | 'skill' | 'cli'

export interface SlashCommandDefinition {
  id: string
  slash: `/${string}` | `$${string}`
  title: string
  description: string
  category: string
  keywords: string[]
  kind: SlashCommandKind
  argumentHint?: string
  agentId?: string
}

export type ComposerToken = { start: number; end: number; query: string; trigger: '/' | '$' | '@' }

// Whitespace and CJK text may introduce a command. URL/path separators may not.
function isComposerBoundary(value: string, start: number): boolean {
  return start === 0 || /[\s\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}，。！？；：（）【】]/u.test(value[start - 1])
}

/** Keep a file path literal when a space or inline command could split the mention. */
export function formatComposerFileMention(path: string): string {
  const needsQuotes = /[\s`]/u.test(path) || Array.from(path.matchAll(/\//g)).some(match => isComposerBoundary(path, match.index))
  if (!needsQuotes) return `@${path}`
  const longestRun = (path.match(/`+/g) ?? []).reduce((length, run) => Math.max(length, run.length), 0)
  const fence = '`'.repeat(longestRun + 1)
  const pad = /^[`\s]|[`\s]$/u.test(path) ? ' ' : ''
  return `@${fence}${pad}${path}${pad}${fence}`
}

const INLINE_FILE_EXTS = new Set([
  'ts', 'tsx', 'mts', 'cts', 'js', 'jsx', 'mjs', 'cjs',
  'py', 'rs', 'go', 'java', 'kt', 'kts', 'c', 'h', 'cc', 'cpp', 'cxx', 'hpp',
  'rb', 'php', 'swift', 'html', 'htm', 'xhtml', 'css', 'scss', 'less', 'sass', 'styl',
  'vue', 'svelte', 'astro', 'sh', 'bash', 'zsh', 'fish', 'ps1', 'psm1', 'bat', 'cmd', 'sql',
  'md', 'markdown', 'mdx', 'rst', 'txt', 'log', 'tex', 'bib',
  'json', 'jsonc', 'jsonl', 'yaml', 'yml', 'toml', 'ini', 'cfg', 'conf', 'env', 'properties',
  'xml', 'csv', 'tsv', 'lock', 'diff', 'patch',
  'pdf', 'doc', 'docx', 'xls', 'xlsx', 'xlsm', 'ppt', 'pptx',
  'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp', 'svg', 'ico', 'tiff', 'tif', 'heic', 'heif',
  'mp3', 'wav', 'm4a', 'flac', 'ogg', 'aac', 'mp4', 'mov', 'webm', 'mkv', 'avi',
  'zip', 'tar', 'gz', '7z', 'rar', 'wasm', 'proto', 'graphql', 'tf', 'zig', 'lua', 'dart',
  'r', 'scala', 'gradle', 'clj', 'ex', 'exs', 'erl', 'hs', 'ml', 'cs', 'fs', 'ipynb',
])

const INLINE_KNOWN_FILENAMES = new Set([
  'makefile', 'dockerfile', 'license', 'readme', 'changelog', 'procfile', 'gemfile', 'rakefile', 'justfile',
  '.gitignore', '.gitattributes', '.editorconfig', '.eslintrc', '.prettierrc', '.env',
])

const NON_FILE_HOSTS = new Set(['docs.rs', 'crates.io'])
const NON_FILE_BARE_IDENTIFIERS = new Set([
  'console.log', 'process.env', 'import.meta.env', 'meta.env',
  'res.json', 'req.json', 'response.json', 'request.json',
  'res.html', 'res.xml', 'res.txt', 'mutex.lock', 'rwlock.lock',
])

export interface ParsedInlineFileRef {
  path: string
  name: string
  displayName: string
  folder: boolean
  line?: number
}

export function parseInlineFileReference(raw: string, allowFolder = false): ParsedInlineFileRef | null {
  const trimmed = raw.trim()
  if (!trimmed || trimmed.length > 260) return null
  if (/[\s<>"{}|^`$;=*?()]/u.test(trimmed)) return null
  if (/^(?:https?:|mailto:|tel:|file:|data:|javascript:|blob:|\/\/)/i.test(trimmed)) return null
  if (NON_FILE_HOSTS.has(trimmed.toLowerCase())) return null

  const posMatch = /(?:#L(\d+)(?:C\d+)?(?:-L?\d+(?:C\d+)?)?|:(\d+)(?:[:-]\d+)?)$/i.exec(trimmed)
  const cleanPath = posMatch ? trimmed.slice(0, posMatch.index) : trimmed
  if (!cleanPath || cleanPath.startsWith('-') || cleanPath.includes('..')) return null

  const isFolder = allowFolder && /[\\/]$/.test(cleanPath) && cleanPath.length > 1
  const stripped = cleanPath.replace(/[\\/]+$/, '')
  const slashIdx = Math.max(stripped.lastIndexOf('/'), stripped.lastIndexOf('\\'))
  const name = slashIdx >= 0 ? stripped.slice(slashIdx + 1) : stripped
  if (!name) return null

  if (!isFolder) {
    const lowerName = name.toLowerCase()
    if (slashIdx < 0 && NON_FILE_BARE_IDENTIFIERS.has(lowerName)) return null
    if (!INLINE_KNOWN_FILENAMES.has(lowerName) && !/^\.env\.[a-z0-9_-]+$/i.test(lowerName)) {
      const dot = lowerName.lastIndexOf('.')
      if (dot <= 0 || dot === lowerName.length - 1) return null
      const ext = lowerName.slice(dot + 1)
      if (!INLINE_FILE_EXTS.has(ext)) return null
      // Reject version tags like `v4.0.6` or numeric ranges
      if (/^v?\d+(?:\.\d+)+$/i.test(lowerName)) return null
    }
  }

  const line = posMatch ? Number(posMatch[1] ?? posMatch[2]) : undefined
  const suffix = posMatch ? trimmed.slice(posMatch.index) : ''
  return {
    path: cleanPath,
    name,
    displayName: `${name}${suffix}`,
    folder: isFolder,
    ...(line !== undefined ? { line } : {}),
  }
}

export interface ComposerFileMentionMatch {
  start: number
  end: number
  token: string
  file: ParsedInlineFileRef
}

export function findComposerFileMentions(value: string): ComposerFileMentionMatch[] {
  if (!value.includes('@')) return []
  const matches: ComposerFileMentionMatch[] = []
  let codeFence = ''
  for (let i = 0; i < value.length; i++) {
    if (value[i] === '`') {
      let end = i + 1
      while (value[end] === '`') end++
      const fence = value.slice(i, end)
      if (!codeFence) codeFence = fence
      else if (fence === codeFence) codeFence = ''
      i = end - 1
      continue
    }
    if (codeFence || value[i] !== '@' || !isComposerBoundary(value, i)) continue
    if (value.slice(value.lastIndexOf('\n', i) + 1, i).trimStart().startsWith('>')) continue

    if (value[i + 1] === '`') {
      let fEnd = i + 2
      while (value[fEnd] === '`') fEnd++
      const fence = value.slice(i + 1, fEnd)
      const closeIdx = value.indexOf(fence, fEnd)
      if (closeIdx > fEnd) {
        const end = closeIdx + fence.length
        let inner = value.slice(fEnd, closeIdx)
        if (inner.startsWith(' ') && inner.endsWith(' ') && inner.length >= 2) {
          inner = inner.slice(1, -1)
        }
        const trimmedInner = inner.trim()
        if (trimmedInner && !trimmedInner.includes('\n')) {
          const folder = /[\\/]$/.test(trimmedInner)
          const stripped = trimmedInner.replace(/[\\/]+$/, '')
          const slashIdx = Math.max(stripped.lastIndexOf('/'), stripped.lastIndexOf('\\'))
          const name = slashIdx >= 0 ? stripped.slice(slashIdx + 1) : stripped
          if (name) {
            matches.push({
              start: i,
              end,
              token: value.slice(i, end),
              file: { path: trimmedInner, name, displayName: name, folder },
            })
            i = end - 1
            continue
          }
        }
      }
      continue
    }

    let end = i + 1
    while (end < value.length && /[^\s`，。！？；：（）【】]/u.test(value[end])) end++
    const rawPath = value.slice(i + 1, end)
    const parsed = parseInlineFileReference(rawPath, true)
    if (parsed) {
      matches.push({ start: i, end, token: value.slice(i, end), file: parsed })
      i = end - 1
    }
  }
  return matches
}

const KNOWN_INLINE_COMMANDS = new Set([
  'plan', 'goal', 'compact', 'review', 'schedule', 'help', 'new', 'reload',
  'settings', 'clear', 'tools', 'attach', 'swarm', 'commit',
  'grill-me', 'teamwork', 'learn', 'boost', 'browser', 'caveman',
  'caveman-review', 'caveman-commit', 'caveman-compress', 'caveman-help', 'caveman-stats',
  'orchestration',
])

export function parseInlineCommandOrSkill(raw: string): { kind: 'skill' | 'command'; name: string; token: string } | null {
  const trimmed = raw.trim()
  if (
    trimmed.startsWith('$')
    && /^\$[a-zA-Z][a-zA-Z0-9_:-]{1,48}$/.test(trimmed)
    && !/^\$[A-Z][A-Z0-9_]*$/.test(trimmed)
  ) {
    return { kind: 'skill', name: trimmed.slice(1), token: trimmed }
  }
  if (trimmed.startsWith('/') && /^\/(?:kivio:)?[a-zA-Z][a-zA-Z0-9_-]{1,36}$/.test(trimmed)) {
    const clean = trimmed.slice(1)
    const base = clean.startsWith('kivio:') ? clean.slice('kivio:'.length) : clean
    if (KNOWN_INLINE_COMMANDS.has(base.toLowerCase())) {
      return { kind: 'command', name: clean, token: trimmed }
    }
  }
  return null
}

export function findInlineCommandOrSkillTokens(value: string): Array<{
  start: number
  end: number
  kind: 'skill' | 'command'
  name: string
  token: string
}> {
  if (!value.includes('/') && !value.includes('$')) return []
  return composerTokens(value).flatMap((tok) => {
    if (tok.trigger === '@') return []
    const full = `${tok.trigger}${tok.query}`
    const parsed = parseInlineCommandOrSkill(full)
    return parsed ? [{ start: tok.start, end: tok.end, ...parsed }] : []
  })
}

function composerTokens(value: string): ComposerToken[] {
  const tokens: ComposerToken[] = []
  let codeFence = ''
  for (let i = 0; i < value.length; i++) {
    if (value[i] === '`') {
      let end = i + 1
      while (value[end] === '`') end++
      const fence = value.slice(i, end)
      if (!codeFence) codeFence = fence
      else if (fence === codeFence) codeFence = ''
      i = end - 1
      continue
    }
    const trigger = value[i]
    if (codeFence || (trigger !== '/' && trigger !== '$' && trigger !== '@') || !isComposerBoundary(value, i)) continue
    if (value.slice(value.lastIndexOf('\n', i) + 1, i).trimStart().startsWith('>')) continue
    if (trigger === '$' && /[0-9]/.test(value[i + 1] ?? '')) continue
    let end = i + 1
    if (trigger === '@') {
      while (end < value.length && /[^\s`，。！？；：（）【】]/u.test(value[end])) end++
    } else {
      while (end < value.length && /[a-zA-Z0-9_:-]/.test(value[end])) end++
    }
    if (value[end] === '/' || value[end] === '.' || value[end] === '\\') continue
    tokens.push({ trigger, start: i, end, query: value.slice(i + 1, end) })
    i = end - 1
  }
  return tokens
}

export function findActiveComposerToken(value: string, cursor: number): ComposerToken | null {
  if (cursor < 0 || cursor > value.length) return null
  const token = composerTokens(value).find(token => token.start < cursor && cursor <= token.end)
  return token ? { ...token, query: value.slice(token.start + 1, cursor) } : null
}

export function findComposerCommands<T extends { slash: string }>(value: string, commands: readonly T[]) {
  return composerTokens(value).flatMap(token => {
    if (token.trigger === '@') return []
    const command = commands.find(item => item.slash.toLowerCase() === `${token.trigger}${token.query.toLowerCase()}`)
    return command ? [{ start: token.start, end: token.end, command }] : []
  })
}

/** Minimal skill shape the popover needs. */
export interface SlashSkill {
  id: string
  name: string
  description?: string
  argumentHint?: string | null
  disableModelInvocation?: boolean
}

const SLASH_NAME_RE = /[^a-z0-9]+/g

/** Default `/slug(name)` trigger token for a skill (lowercased, dashed). */
export function skillSlashToken(skill: SlashSkill): `/${string}` {
  const slug = skill.name
    .toLowerCase()
    .replace(SLASH_NAME_RE, '-')
    .replace(/^-+|-+$/g, '')
  const token = slug || skill.id.toLowerCase()
  return `/${token}` as `/${string}`
}

/**
 * Merge built-in action commands with enabled skills into one popover list.
 * `disableModelInvocation` is NOT a filter here — it only gates model
 * auto-invocation, while an explicit user slash command may still trigger such
 * a skill. Callers pass already-enabled skills.
 */
export function buildSlashCommands(
  actions: SlashCommandDefinition[],
  enabledSkills: SlashSkill[],
): SlashCommandDefinition[] {
  const skillCommands = enabledSkills.map<SlashCommandDefinition>((skill) => {
    const slash = skillSlashToken(skill)
    return {
      id: `skill:${skill.id}`,
      slash,
      title: slash,
      description: skill.description?.trim() || skill.name,
      category: 'Skills',
      keywords: [skill.id, skill.name, slash.slice(1)].map((item) => item.toLowerCase()),
      kind: 'skill',
      argumentHint: skill.argumentHint?.trim() || undefined,
    }
  })
  return [...actions, ...skillCommands]
}

/** Case-insensitive fuzzy match against a slash command's searchable fields. */
export function commandMatches(command: SlashCommandDefinition, query: string): boolean {
  const normalized = query.trim().toLowerCase()
  if (!normalized) return true
  const searchable = [
    command.slash.slice(1),
    command.title,
    command.description,
    command.category,
    ...command.keywords,
  ].map((item) => item.toLowerCase())
  return searchable.some((item) => item.includes(normalized))
}
