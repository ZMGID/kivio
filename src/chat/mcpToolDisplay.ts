import { peekSettings } from '../api/settingsCache'
import { parsedRecord, record, text } from '../api/subagents'
import { kivioMcpInvocation } from './kivioMcpTool'
import type { ToolCallRecord } from './types'

export interface ParsedMcpToolCall {
  /** Normalized server/integration slug used for brand icon matching (e.g. "github", "chrome-devtools"). */
  serverKey: string
  /** Human-readable server/integration display name (e.g. "GitHub", "Chrome DevTools", "Context7"). */
  serverDisplayName: string
  /** Clean tool name with mcp/server prefixes removed, preserving original case (e.g. "search_branches", "searchPages"). */
  toolName: string
  /** Original raw tool name before stripping prefixes. */
  rawName: string
}

export interface McpArgumentEntry {
  key: string
  value: string
  multiline: boolean
}

const KNOWN_SERVER_NAMES: Record<string, string> = {
  github: 'GitHub',
  gh: 'GitHub',
  gitlab: 'GitLab',
  notion: 'Notion',
  figma: 'Figma',
  linear: 'Linear',
  slack: 'Slack',
  discord: 'Discord',
  chrome: 'Chrome',
  chromedevtools: 'Chrome DevTools',
  playwright: 'Playwright',
  puppeteer: 'Puppeteer',
  google: 'Google',
  gdrive: 'Google Drive',
  googledrive: 'Google Drive',
  gdocs: 'Google Docs',
  googledocs: 'Google Docs',
  gsheets: 'Google Sheets',
  googlesheets: 'Google Sheets',
  gslides: 'Google Slides',
  googleslides: 'Google Slides',
  gcal: 'Google Calendar',
  googlecalendar: 'Google Calendar',
  gmail: 'Gmail',
  googlemail: 'Gmail',
  googlecloud: 'Google Cloud',
  gcp: 'Google Cloud',
  cloudflare: 'Cloudflare',
  vercel: 'Vercel',
  supabase: 'Supabase',
  firebase: 'Firebase',
  aws: 'AWS',
  azure: 'Azure',
  huggingface: 'Hugging Face',
  hf: 'Hugging Face',
  openai: 'OpenAI',
  claude: 'Claude',
  anthropic: 'Claude',
  perplexity: 'Perplexity',
  tavily: 'Tavily',
  exa: 'Exa',
  brave: 'Brave Search',
  bravesearch: 'Brave Search',
  context7: 'Context7',
  postgres: 'PostgreSQL',
  postgresql: 'PostgreSQL',
  mysql: 'MySQL',
  sqlite: 'SQLite',
  mongodb: 'MongoDB',
  mongo: 'MongoDB',
  redis: 'Redis',
  sentry: 'Sentry',
  jira: 'Jira',
  confluence: 'Confluence',
  atlassian: 'Atlassian',
  stripe: 'Stripe',
  shopify: 'Shopify',
  airtable: 'Airtable',
  obsidian: 'Obsidian',
  snowflake: 'Snowflake',
  zapier: 'Zapier',
  docker: 'Docker',
  kubernetes: 'Kubernetes',
  k8s: 'Kubernetes',
  filesystem: 'Filesystem',
  fetch: 'Fetch',
  memory: 'Memory',
  sequentialthinking: 'Sequential Thinking',
  feishu: 'Feishu',
  lark: 'Lark',
  dingtalk: 'DingTalk',
  x: 'X',
  twitter: 'X',
  grok: 'Grok',
  xai: 'Grok',
  kimi: 'Kimi',
  deepseek: 'DeepSeek',
  ollama: 'Ollama',
  zhipu: 'Zhipu',
  bocha: 'Bocha',
  serper: 'Serper',
  tinyfish: 'TinyFish',
  searxng: 'SearXNG',
  sofya: 'Sofya',
  specstream: 'SpecStream',
  keenable: 'Keenable',
}

const WRAPPER_SERVERS = new Set([
  'codex_apps',
  'codex-apps',
  'chatgpt_apps',
  'chatgpt-apps',
  'openai_apps',
  'openai-apps',
])

const MULTIWORD_SINGLE_UNDERSCORE_PREFIXES = [
  'codex_apps',
  'chatgpt_apps',
  'openai_apps',
  'google_drive',
  'google_docs',
  'google_sheets',
  'google_slides',
  'google_calendar',
  'google_cloud',
  'chrome_devtools',
  'brave_search',
  'sequential_thinking',
]

const KIVIO_SERVER_RE = /^(?:kivio[-_]server|kivio)$/i
const KIVIO_TOOL_PREFIX_RE = /^(?:Run |Running |Calling )?(?:(?:mcp__|mcp_)?kivio[-_]server(?:__|[./_])|(?:mcp__|mcp_)?kivio(?:__|[./]))/i
const HEX_HASH_RE = /^[a-f0-9]{8}$/i

function isKivioServerIdentity(value: string): boolean {
  return KIVIO_SERVER_RE.test(value.trim())
}

function compactKey(value: string): string {
  return value.trim().toLowerCase().replace(/[^a-z0-9]+/g, '')
}

function configuredServerName(serverId: string, serverNames?: ReadonlyMap<string, string>): string {
  if (!serverId) return ''
  const fromOverride = serverNames?.get(serverId)?.trim()
  if (fromOverride) return fromOverride
  const servers = peekSettings()?.chatTools?.servers
  if (!servers?.length) return ''
  const found = servers.find((server) => server.id === serverId)
  return found?.name?.trim() || ''
}

function unwrapServerSlug(server: string): string {
  const trimmed = server.trim()
  if (!trimmed) return ''
  // Claude.ai connector prefix: `claude_ai_Linear` / `claude_ai_Google_Calendar`
  if (/^claude[_-]ai[_-]/i.test(trimmed)) {
    const rest = trimmed.replace(/^claude[_-]ai[_-]+/i, '').trim()
    if (rest) return rest
  }
  // Claude Code plugin MCP prefix: `plugin_linear_linear` / `plugin_figma_figma`
  if (/^plugin[_-]/i.test(trimmed)) {
    const rest = trimmed.replace(/^plugin[_-]+/i, '').trim()
    if (rest) {
      const parts = rest.split(/[_-]+/).filter(Boolean)
      if (parts.length >= 2 && parts.length % 2 === 0) {
        const half = parts.length / 2
        const left = parts.slice(0, half).join('_').toLowerCase()
        const right = parts.slice(half).join('_').toLowerCase()
        if (left === right) return parts.slice(0, half).join('_')
      }
      return rest
    }
  }
  return trimmed
}

function stripServerNoiseSuffix(server: string): string {
  const stripped = server
    .trim()
    .replace(/(?:[-_\s]+(?:mcp|server))+$/i, '')
    .trim()
  return stripped || server.trim()
}

const UPPERCASE_SERVER_PARTS = new Set([
  'ai', 'api', 'aws', 'bi', 'cd', 'ci', 'cli', 'db', 'fs', 'gcp', 'hr', 'id',
  'io', 'ip', 'k8s', 'llm', 'mcp', 'ml', 'ocr', 'os', 'pdf', 'pr', 'qa', 'rag',
  's3', 'sdk', 'sql', 'ssh', 'ui', 'url', 'ux',
])

export function formatMcpServerName(rawServer: string): string {
  const unwrapped = unwrapServerSlug(rawServer)
  if (!unwrapped) return ''
  const cleaned = stripServerNoiseSuffix(unwrapped)
  const known = KNOWN_SERVER_NAMES[compactKey(cleaned)] ?? KNOWN_SERVER_NAMES[compactKey(unwrapped)]
  if (known) return known
  // Preserve already-styled mixed-case names (e.g. "OfficeCLI", "MyMCP") or non-ASCII names (e.g. "公司知识库").
  if (/[^\x20-\x7e]/.test(unwrapped)) return unwrapped
  if (/[A-Z]/.test(cleaned) && /[a-z]/.test(cleaned) && !cleaned.includes('_')) {
    return cleaned.replace(/-/g, ' ')
  }
  return cleaned
    .split(/[-_\s]+/)
    .filter(Boolean)
    .map((part) => {
      const lower = part.toLowerCase()
      const partKnown = KNOWN_SERVER_NAMES[lower]
      if (partKnown) return partKnown
      if (UPPERCASE_SERVER_PARTS.has(lower)) return lower.toUpperCase()
      return part.charAt(0).toUpperCase() + lower.slice(1)
    })
    .join(' ')
}

function stripWrapperDisplayPrefix(name: string): string {
  return name
    .trim()
    .replace(/^(?:Run |Running |Calling )/i, '')
    .replace(/\s*\(MCP\)$/i, '')
    .replace(/\?$/, '')
    .trim()
}

function splitWrapperTool(serverPart: string, toolPart: string): { server: string; tool: string } {
  const lowerServer = serverPart.trim().toLowerCase()
  if (WRAPPER_SERVERS.has(lowerServer)) {
    const match = /^([a-z0-9][a-z0-9_-]*)(?:__|[./:])(.+)$/i.exec(toolPart.trim())
    if (match?.[1] && match[2]) {
      return { server: match[1], tool: match[2] }
    }
  }
  return { server: serverPart, tool: toolPart }
}

function stripRedundantToolPrefix(serverKey: string, toolName: string): string {
  const cleanTool = toolName.trim()
  const cleanServer = stripServerNoiseSuffix(unwrapServerSlug(serverKey))
  if (!cleanServer || !cleanTool) return cleanTool
  const escaped = cleanServer.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  const prefixed = new RegExp(`^${escaped}(?:__|[_./:-])(.+)$`, 'i').exec(cleanTool)
  if (prefixed?.[1] && prefixed[1].trim()) return prefixed[1].trim()
  return cleanTool
}

function splitQualifiedName(candidate: string): { server: string; tool: string } | null {
  const clean = stripWrapperDisplayPrefix(candidate)
  if (!clean) return null

  // 1. Standard `mcp__<server>__<tool>` (Codex, Claude Code, Kivio Agent, dsh, Pi, Hermes, Kimi).
  if (/^mcp__/i.test(clean)) {
    const rest = clean.slice(5)
    const sep = rest.indexOf('__')
    if (sep > 0 && sep + 2 < rest.length) {
      return splitWrapperTool(rest.slice(0, sep), rest.slice(sep + 2))
    }
    const altSep = /^([a-z0-9][a-z0-9_-]*)[./:](.+)$/i.exec(rest)
    if (altSep?.[1] && altSep[2]) {
      return splitWrapperTool(altSep[1], altSep[2])
    }
    return { server: '', tool: rest }
  }

  // 2. Single-underscore `mcp_<server>_<tool>` (Antigravity ACP, Gemini CLI).
  if (/^mcp_/i.test(clean)) {
    const rest = clean.slice(4)
    if (!rest) return null
    const lowerRest = rest.toLowerCase()
    for (const prefix of MULTIWORD_SINGLE_UNDERSCORE_PREFIXES) {
      if (lowerRest.startsWith(`${prefix}_`) && rest.length > prefix.length + 1) {
        return splitWrapperTool(rest.slice(0, prefix.length), rest.slice(prefix.length + 1))
      }
      if (lowerRest.startsWith(`${prefix}.`) || lowerRest.startsWith(`${prefix}/`) || lowerRest.startsWith(`${prefix}:`)) {
        return splitWrapperTool(rest.slice(0, prefix.length), rest.slice(prefix.length + 1))
      }
    }
    const doubleSep = rest.indexOf('__')
    if (doubleSep > 0 && doubleSep + 2 < rest.length) {
      return splitWrapperTool(rest.slice(0, doubleSep), rest.slice(doubleSep + 2))
    }
    const singleSep = /^([a-z0-9][a-z0-9-]*)[_./:](.+)$/i.exec(rest)
    if (singleSep?.[1] && singleSep[2]) {
      return splitWrapperTool(singleSep[1], singleSep[2])
    }
    return { server: '', tool: rest }
  }

  return null
}

function splitLooseQualifiedName(candidate: string): { server: string; tool: string } | null {
  const clean = stripWrapperDisplayPrefix(candidate)
  if (!clean) return null
  const strict = splitQualifiedName(clean)
  if (strict) return strict
  const sep = /^([a-z0-9][a-z0-9_-]*)(?:__|[./:])([a-z0-9][a-z0-9_.:-]*)$/i.exec(clean)
  if (sep?.[1] && sep[2] && !/^(?:mcp|native)$/i.test(sep[1])) {
    return splitWrapperTool(sep[1], sep[2])
  }
  return null
}

function acpFrame(toolCall: ToolCallRecord): Record<string, unknown> | null {
  if (toolCall.source !== 'external_cli') return null
  const structured = record(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured.sessionUpdate === 'tool_call' || structured.sessionUpdate === 'tool_call_update') return structured
  const parsed = parsedRecord(toolCall.arguments ?? toolCall.args ?? toolCall.input)
  if (parsed.sessionUpdate === 'tool_call' || parsed.sessionUpdate === 'tool_call_update') return parsed
  return null
}

/**
 * Single authoritative detector & parser for third-party MCP tool calls across
 * Kivio Agent (`source === 'mcp'`) and all external CLIs (`source === 'external_cli'`).
 * Returns `null` for Kivio builtin tools, skills, mixer tools, and Kivio-server tools.
 */
export function parseMcpToolCall(
  toolCall: ToolCallRecord,
  serverNames?: ReadonlyMap<string, string>,
): ParsedMcpToolCall | null {
  if (toolCall.source === 'native' || toolCall.source === 'skill' || toolCall.source === 'mixer') {
    return null
  }
  if (kivioMcpInvocation(toolCall)) return null

  const rawName = (toolCall.tool_name || toolCall.toolName || toolCall.name || '').trim()
  const explicitServerName = (toolCall.server_name || toolCall.serverName || '').trim()
  const explicitServerId = (toolCall.server_id || toolCall.serverId || '').trim()
  if (isKivioServerIdentity(explicitServerName) || isKivioServerIdentity(explicitServerId) || KIVIO_TOOL_PREFIX_RE.test(rawName)) {
    return null
  }

  const frame = acpFrame(toolCall)
  const meta = frame ? record(frame._meta) : {}
  const geminiMcp = record(meta['gemini-cli']).mcp
  const geminiMcpRecord = record(geminiMcp)
  const xaiTool = record(meta['x.ai/tool'])
  const rawOutput = frame ? record(frame.rawOutput) : {}
  const frameName = frame ? (text(frame.name) || text(frame.toolName) || text(frame.title)).trim() : ''

  const grokMcpServer = rawOutput.type === 'MCP' ? text(rawOutput.server_name).trim() : ''
  const grokMcpTool = rawOutput.type === 'MCP' ? text(rawOutput.tool_name).trim() : ''
  const xaiNamespace = text(xaiTool.namespace).trim()
  const xaiMcpServer = xaiNamespace && xaiNamespace !== 'grok_build' ? xaiNamespace : ''
  const xaiMcpTool = xaiMcpServer ? text(xaiTool.name).trim() : ''
  const geminiServer = text(geminiMcpRecord.serverName || geminiMcpRecord.server || geminiMcpRecord.server_name).trim()
  const geminiTool = text(geminiMcpRecord.toolName || geminiMcpRecord.tool || geminiMcpRecord.tool_name).trim()

  const isExplicitMcp =
    toolCall.source === 'mcp'
    || Boolean(explicitServerName || explicitServerId)
    || meta.is_mcp_tool_call === true
    || Boolean(geminiMcp)
    || Boolean(grokMcpServer)
    || Boolean(xaiMcpServer)

  let parsedServer = ''
  let parsedTool = ''

  if (grokMcpServer && grokMcpTool) {
    parsedServer = grokMcpServer
    parsedTool = grokMcpTool
  } else if (xaiMcpServer && xaiMcpTool) {
    parsedServer = xaiMcpServer
    parsedTool = xaiMcpTool
  } else if (geminiServer || geminiTool) {
    parsedServer = geminiServer
    parsedTool = geminiTool || stripWrapperDisplayPrefix(frameName || rawName)
  } else {
    const candidates = [rawName, frameName].filter(Boolean)
    for (const candidate of candidates) {
      const strict = splitQualifiedName(candidate)
      if (strict) {
        parsedServer = strict.server
        parsedTool = strict.tool
        break
      }
    }
    if (!parsedTool && isExplicitMcp) {
      for (const candidate of candidates) {
        const loose = splitLooseQualifiedName(candidate)
        if (loose) {
          parsedServer = loose.server
          parsedTool = loose.tool
          break
        }
      }
      if (!parsedTool) {
        parsedTool = stripWrapperDisplayPrefix(frameName || rawName)
      }
    }
  }

  if (!parsedTool && !parsedServer) return null
  if (isKivioServerIdentity(parsedServer)) return null

  const resolvedConfigName = configuredServerName(explicitServerId, serverNames)
  // Kivio Agent compacts long server_ids (>16 chars) into an 8-hex-char hash inside `mcp__<hash>__<tool>`.
  const hashedWireServer = toolCall.source === 'mcp' && HEX_HASH_RE.test(parsedServer)
  const effectiveServerSource =
    explicitServerName
    || resolvedConfigName
    || (hashedWireServer ? explicitServerId : '')
    || parsedServer
    || explicitServerId

  const serverKey = stripServerNoiseSuffix(unwrapServerSlug(effectiveServerSource || parsedServer)).toLowerCase()
  const serverDisplayName = effectiveServerSource
    ? (resolvedConfigName && effectiveServerSource === resolvedConfigName
        ? resolvedConfigName
        : formatMcpServerName(effectiveServerSource))
    : ''

  const cleanTool = stripRedundantToolPrefix(serverKey || parsedServer, parsedTool || stripWrapperDisplayPrefix(rawName))
  if (!cleanTool) return null

  return {
    serverKey,
    serverDisplayName,
    toolName: cleanTool,
    rawName: rawName || frameName || cleanTool,
  }
}

/**
 * Primary display label for an MCP tool call row (e.g. "GitHub · search_branches"
 * or "MCP · search_docs" when the server name is unavailable).
 */
export function formatMcpToolLabel(parsed: ParsedMcpToolCall): string {
  return parsed.serverDisplayName
    ? `${parsed.serverDisplayName} · ${parsed.toolName}`
    : `MCP · ${parsed.toolName}`
}

/** Hover/expanded subtitle identifying the MCP server and clean tool name. */
export function formatMcpSubtitle(parsed: ParsedMcpToolCall): string {
  return parsed.serverDisplayName
    ? `MCP · ${parsed.serverDisplayName} · ${parsed.toolName}`
    : `MCP · ${parsed.toolName}`
}

// ---------------------------------------------------------------------------
// Semantic parameter summarizer (inline row) & structured formatter (expanded)
// ---------------------------------------------------------------------------

const NOISE_ARG_KEYS = new Set([
  'page',
  'pagesize',
  'perpage',
  'limit',
  'offset',
  'cursor',
  'nextcursor',
  'maxresults',
  'topk',
  'count',
  'sort',
  'sortby',
  'order',
  'direction',
  'format',
  'outputformat',
  'raw',
  'verbose',
  'debug',
  'timeout',
  'timeoutms',
  'fields',
  'tokens',
  'maxtokens',
  'fullpage',
  'readonly',
])

const SENSITIVE_ARG_RE = /(?:^|_)(?:token|secret|password|passwd|apikey|api_key|authorization|auth|cookie|credential|private_key|privatekey|access_token|refresh_token|client_secret)$/i

const OWNER_KEYS = ['owner', 'org', 'organization', 'namespace'] as const
const REPO_KEYS = ['repo', 'repository', 'repo_name', 'repository_name', 'reponame', 'project'] as const
const NUMBER_KEYS = ['pull_number', 'pullNumber', 'pr_number', 'prNumber', 'issue_number', 'issueNumber', 'number'] as const

const PRIORITY_ARG_KEYS = [
  // Search / query
  'query', 'q', 'search', 'search_query', 'searchQuery', 'keyword', 'keywords', 'pattern', 'sql', 'jql', 'filter',
  // Titles / subjects
  'title', 'name', 'subject', 'summary', 'topic', 'label',
  // Resources / locations / IDs
  'url', 'uri', 'href', 'path', 'file_path', 'filePath', 'file', 'filename',
  'libraryId', 'library_id', 'libraryName', 'library_name', 'package',
  'channel', 'channel_id', 'channelId', 'team', 'workspace', 'database', 'table', 'collection', 'index',
  'page_id', 'pageId', 'document_id', 'documentId', 'doc_id', 'docId',
  'fileKey', 'file_key', 'nodeId', 'node_id', 'issue_id', 'issueId', 'id', 'key',
  // VCS / actions / states
  'branch', 'ref', 'head', 'base', 'sha', 'commit', 'action', 'operation', 'method', 'command', 'mode', 'type', 'state', 'status',
  // Prompts / messages
  'prompt', 'message', 'text', 'body', 'content', 'description',
] as const

function compactInline(value: string, max: number): string {
  const cleaned = value.replace(/\s+/g, ' ').trim()
  if (cleaned.length <= max) return cleaned
  return `${cleaned.slice(0, max).trimEnd()}…`
}

function scalarSummary(value: unknown, max = 60): string {
  if (value == null) return ''
  if (typeof value === 'string') return compactInline(value, max)
  if (typeof value === 'number' && Number.isFinite(value)) return String(value)
  if (typeof value === 'boolean') return String(value)
  if (Array.isArray(value)) {
    const items = value
      .map((item) => (typeof item === 'string' || typeof item === 'number' ? String(item).trim() : ''))
      .filter(Boolean)
    if (!items.length) return ''
    if (items.length <= 2) return compactInline(items.join(', '), max)
    return compactInline(`${items.slice(0, 2).join(', ')} +${items.length - 2}`, max)
  }
  return ''
}

function pickKey(
  args: Record<string, unknown>,
  candidates: readonly string[],
  used: Set<string>,
): { key: string; value: string } | null {
  for (const key of candidates) {
    if (used.has(key) || !Object.hasOwn(args, key)) continue
    const summary = scalarSummary(args[key])
    if (summary) return { key, value: summary }
  }
  return null
}

function isNoiseKey(key: string): boolean {
  const folded = key.toLowerCase().replace(/[^a-z0-9]/g, '')
  return NOISE_ARG_KEYS.has(folded) || /^include/.test(folded) || /^return/.test(folded)
}

function isSensitiveKey(key: string): boolean {
  return SENSITIVE_ARG_RE.test(key.trim())
}

/**
 * Produces a concise, human-scannable parameter summary for collapsed MCP rows.
 * Example: `{"owner":"ZMGID","page_size":3,"query":"main","repo_name":"eastforce-web"}`
 *       -> `"ZMGID/eastforce-web · main"`
 */
export function summarizeMcpArguments(args: Record<string, unknown> | null): string {
  if (!args) return ''
  const keys = Object.keys(args)
  if (keys.length === 0) return ''

  const used = new Set<string>()
  const parts: string[] = []
  const pushPart = (value: string) => {
    const trimmed = compactInline(value, 72)
    if (trimmed && !parts.includes(trimmed)) parts.push(trimmed)
  }

  // 1. Combine repo coordinates (`owner/repo`, optional `#number`).
  const owner = pickKey(args, OWNER_KEYS, used)
  const repo = pickKey(args, REPO_KEYS, used)
  const itemNumber = pickKey(args, NUMBER_KEYS, used)
  const numericRef = itemNumber && /^\d+$/.test(itemNumber.value) ? `#${itemNumber.value}` : ''

  if (owner && repo) {
    used.add(owner.key)
    used.add(repo.key)
    const slug = repo.value.includes('/') ? repo.value : `${owner.value}/${repo.value}`
    if (numericRef && itemNumber) {
      used.add(itemNumber.key)
      pushPart(`${slug}${numericRef}`)
    } else {
      pushPart(slug)
    }
  } else if (repo) {
    used.add(repo.key)
    if (numericRef && itemNumber) {
      used.add(itemNumber.key)
      pushPart(`${repo.value}${numericRef}`)
    } else {
      pushPart(repo.value)
    }
  } else if (numericRef && itemNumber) {
    used.add(itemNumber.key)
    pushPart(numericRef)
  }

  // 2. Priority semantic keys (up to 3 total parts).
  for (const key of PRIORITY_ARG_KEYS) {
    if (parts.length >= 3) break
    if (used.has(key) || !Object.hasOwn(args, key) || isSensitiveKey(key)) continue
    const value = scalarSummary(args[key])
    if (!value) continue
    used.add(key)
    pushPart(value)
  }

  // 3. Fallback: first 2 readable non-noise, non-sensitive scalar/array entries.
  if (parts.length === 0) {
    for (const key of keys) {
      if (parts.length >= 2) break
      if (used.has(key) || isNoiseKey(key) || isSensitiveKey(key)) continue
      const value = scalarSummary(args[key], 48)
      if (!value) continue
      used.add(key)
      pushPart(keys.length === 1 && typeof args[key] === 'string' ? value : `${key}: ${value}`)
    }
  }

  return compactInline(parts.join(' · '), 140)
}

/** Structured key-value entries for the expanded MCP disclosure body. */
export function mcpArgumentEntries(args: Record<string, unknown> | null): McpArgumentEntry[] {
  if (!args) return []
  const entries: McpArgumentEntry[] = []
  for (const [key, value] of Object.entries(args)) {
    if (value === undefined) continue
    if (typeof value === 'string') {
      const multiline = value.includes('\n') || value.length > 120
      entries.push({ key, value: value.length > 1200 ? `${value.slice(0, 1200)}…` : value, multiline })
    } else if (typeof value === 'number' || typeof value === 'boolean' || value === null) {
      entries.push({ key, value: String(value), multiline: false })
    } else {
      try {
        const formatted = JSON.stringify(value, null, 2)
        const clipped = formatted.length > 1200 ? `${formatted.slice(0, 1200)}…` : formatted
        entries.push({ key, value: clipped, multiline: clipped.includes('\n') || clipped.length > 80 })
      } catch {
        entries.push({ key, value: String(value), multiline: false })
      }
    }
  }
  return entries
}

/**
 * Unwraps an MCP wire result envelope (`{"content":[{"type":"text","text":"..."}]}`)
 * so expanded third-party MCP results show readable content instead of raw envelope JSON.
 */
export function unwrapMcpResultText(raw: unknown): string | undefined {
  if (raw == null) return undefined
  let payload: unknown = raw
  if (typeof raw === 'string') {
    const trimmed = raw.trim()
    if (!trimmed.startsWith('{') && !trimmed.startsWith('[')) return undefined
    try {
      payload = JSON.parse(trimmed)
    } catch {
      return undefined
    }
  }
  const envelope = record(payload)
  const blocks = Array.isArray(payload) ? payload : envelope.content
  if (!Array.isArray(blocks) || blocks.length === 0) return undefined
  const texts = blocks
    .map(record)
    .filter((block) => block.type === 'text' && typeof block.text === 'string' && block.text.trim())
    .map((block) => text(block.text))
  if (texts.length === 0) return undefined
  return texts.join('\n')
}
