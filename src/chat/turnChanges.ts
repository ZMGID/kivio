import { chatApi } from './api'
import { kivioMcpInvocation } from './kivioMcpTool'
import { canonicalToolName, isAcpToolCall, toolDisplayArguments, toolRecordRawName } from './segments'
import { normalizeToolCallStatus } from './toolStatus'
import type { ChatMessage, ToolCallRecord, TurnDiffFile, TurnDiffSummary } from './types'

export type TurnFileStatus = 'A' | 'M' | 'D' | 'R'

export interface TurnChangedFileItem {
  path: string
  oldPath?: string
  basename: string
  directory: string
  status: TurnFileStatus
  additions: number
  deletions: number
  binary: boolean
}

export interface TurnChangesView {
  totalFiles: number
  additions: number
  deletions: number
  files: TurnChangedFileItem[]
  truncated: boolean
  diffId?: string
  fallbackPatch?: string
  /** Set when historical persisted files were narrowed to this turn's explicit tool paths. */
  scopedPatchPaths?: boolean
}

export interface TurnChangesTreeDirectoryNode {
  kind: 'directory'
  name: string
  path: string
  additions: number
  deletions: number
  fileCount: number
  children: TurnChangesTreeNode[]
}

export interface TurnChangesTreeFileNode {
  kind: 'file'
  name: string
  path: string
  file: TurnChangedFileItem
}

export type TurnChangesTreeNode = TurnChangesTreeDirectoryNode | TurnChangesTreeFileNode

export interface ConversationTurnChangesItem {
  messageId: string
  turnIndex: number
  timestamp?: number
  changes: TurnChangesView
}

const PATCH_CACHE_LIMIT = 64
const turnPatchCache = new Map<string, string>()

export function clearTurnPatchCache(): void {
  turnPatchCache.clear()
}

export function formatCompactDiffCount(value: number): string {
  if (value < 1_000) return String(value)
  if (value < 999_500) {
    const k = value / 1_000
    return `${k < 10 ? k.toFixed(1).replace(/\.0$/, '') : Math.round(k)}k`
  }
  const m = value / 1_000_000
  return `${m < 10 ? m.toFixed(1).replace(/\.0$/, '') : Math.round(m)}m`
}

function normalizePathForMatch(raw: string): string {
  return cleanDisplayPath(raw)
    .replace(/^\/+|\/+$/g, '')
    .toLowerCase()
}

function pathsReferToSameFile(gitPath: string, candidatePath: string): boolean {
  const a = normalizePathForMatch(gitPath)
  const b = normalizePathForMatch(candidatePath)
  if (!a || !b) return false
  return a === b || a.endsWith(`/${b}`) || b.endsWith(`/${a}`)
}

function stripPatchGitPrefix(raw: string): string {
  let clean = raw.trim()
  if (clean.startsWith('"') && clean.endsWith('"') && clean.length >= 2) {
    clean = clean.slice(1, -1)
  }
  if (clean.startsWith('a/') || clean.startsWith('b/')) {
    clean = clean.slice(2)
  }
  return clean
}

export function filterUnifiedPatchToFiles(
  patch: string,
  allowedFiles: readonly Pick<TurnChangedFileItem, 'path' | 'oldPath'>[],
): string {
  if (!patch.trim() || allowedFiles.length === 0) return ''
  const sections: string[] = []
  const lines = patch.split('\n')
  let current: string[] = []
  let keepCurrent = false

  const flush = () => {
    if (keepCurrent && current.length > 0) {
      sections.push(current.join('\n').replace(/\n+$/, ''))
    }
    current = []
    keepCurrent = false
  }

  const matchesAllowed = (candidate: string): boolean => {
    if (!candidate || candidate === '/dev/null') return false
    return allowedFiles.some(
      (item) =>
        pathsReferToSameFile(item.path, candidate)
        || (item.oldPath ? pathsReferToSameFile(item.oldPath, candidate) : false),
    )
  }

  for (const line of lines) {
    if (line.startsWith('diff --git ')) {
      flush()
      current.push(line)
      const headerMatch = /^diff --git ("?a\/.+?"?) ("?b\/.+"?)$/.exec(line)
      if (headerMatch) {
        const oldP = stripPatchGitPrefix(headerMatch[1])
        const newP = stripPatchGitPrefix(headerMatch[2])
        keepCurrent = matchesAllowed(newP) || matchesAllowed(oldP)
      }
      continue
    }
    if (current.length === 0) continue
    current.push(line)
    if (!keepCurrent && (line.startsWith('--- ') || line.startsWith('+++ '))) {
      const marker = stripPatchGitPrefix(line.slice(4).split('\t')[0] ?? '')
      if (matchesAllowed(marker)) keepCurrent = true
    }
  }
  flush()
  return sections.join('\n')
}

export async function loadTurnChangesPatch(
  conversationId: string | null | undefined,
  changes: TurnChangesView,
): Promise<string> {
  if (changes.diffId && conversationId) {
    const key = `${conversationId}:${changes.diffId}`
    let patch = turnPatchCache.get(key)
    if (patch === undefined) {
      patch = await chatApi.getTurnDiff(conversationId, changes.diffId)
      turnPatchCache.set(key, patch)
      if (turnPatchCache.size > PATCH_CACHE_LIMIT) {
        const oldest = turnPatchCache.keys().next().value
        if (oldest) turnPatchCache.delete(oldest)
      }
    }
    return changes.scopedPatchPaths ? filterUnifiedPatchToFiles(patch, changes.files) : patch
  }
  return changes.fallbackPatch ?? ''
}

function cleanDisplayPath(raw: string): string {
  const trimmed = raw
    .replace(/^(\\\\\?\\|\/\/\?\/)/, '')
    .replace(/\\/g, '/')
    .replace(/^\.\//, '')
    .trim()
  return trimmed.startsWith('@') && trimmed.slice(1).includes('/') ? trimmed.slice(1) : trimmed
}

function splitDisplayPath(path: string): { basename: string; directory: string } {
  const normalized = cleanDisplayPath(path)
  const idx = normalized.lastIndexOf('/')
  if (idx < 0) return { basename: normalized, directory: '' }
  return {
    basename: normalized.slice(idx + 1) || normalized,
    directory: normalized.slice(0, idx),
  }
}

function normalizeStatus(status: string | undefined): TurnFileStatus {
  switch ((status ?? '').toUpperCase()) {
    case 'A':
    case 'CREATE':
      return 'A'
    case 'D':
    case 'DELETE':
      return 'D'
    case 'R':
    case 'RENAME':
      return 'R'
    default:
      return 'M'
  }
}

function toChangedFileItem(file: TurnDiffFile): TurnChangedFileItem {
  const path = cleanDisplayPath(file.path)
  const { basename, directory } = splitDisplayPath(path)
  return {
    path,
    oldPath: file.oldPath ? cleanDisplayPath(file.oldPath) : undefined,
    basename,
    directory,
    status: normalizeStatus(file.status),
    additions: file.additions,
    deletions: file.deletions,
    binary: Boolean(file.binary),
  }
}

function fromPersistedSummary(summary: TurnDiffSummary): TurnChangesView | null {
  if (summary.totalFiles <= 0 || summary.files.length === 0) return null
  return {
    totalFiles: summary.totalFiles,
    additions: summary.additions,
    deletions: summary.deletions,
    files: summary.files.map(toChangedFileItem),
    truncated: Boolean(summary.truncated),
    diffId: summary.diffId ?? undefined,
  }
}

function asObject(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function asString(value: unknown): string {
  return typeof value === 'string' ? value : ''
}

function asNumber(value: unknown): number {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : 0
}

function firstNonEmptyString(...values: unknown[]): string {
  for (const value of values) {
    if (typeof value === 'string' && value.trim()) return value.trim()
  }
  return ''
}

function countLines(text: string): number {
  if (!text) return 0
  return text.endsWith('\n') ? text.slice(0, -1).split('\n').length : text.split('\n').length
}

// ---------------------------------------------------------------------------
// Tool Mutation Scope Classification (guards historical & live records alike)
// ---------------------------------------------------------------------------

const EXPLICIT_FILE_CANONICAL_NAMES = new Set([
  'write',
  'write_file',
  'edit',
  'edit_file',
  'delete',
  'delete_file',
  'remove_file',
  'move',
  'move_file',
  'rename',
  'rename_file',
  'copy',
  'copy_file',
  'filechange',
])

const SHELL_CANONICAL_NAMES = new Set([
  'bash',
  'run_command',
  'commandexecution',
])

const NON_MUTATING_CANONICAL_NAMES = new Set([
  'read',
  'read_file',
  'image_view',
  'view_file_outline',
  'view_code_item',
  'grep',
  'search_files',
  'code_search',
  'glob',
  'glob_files',
  'list_dir',
  'web_search',
  'google_web_search',
  'x_search',
  'web_fetch',
  'web_find_in_page',
  'knowledge_search',
  'todo_write',
  'todo_read',
  'update_focus',
  'update_topic',
  'ask_user',
  'ask_question',
  'enter_plan_mode',
  'exit_plan_mode',
  'save_plan',
  'skill',
  'skill_view',
  'skills_list',
  'memory_search',
  'session_search',
  'tool_search',
  'html_render',
  'html_preview',
  'present_artifacts',
  'mixer_vision',
  'mixer_generate_image',
  'image_generation',
  'video_gen',
  'lsp',
  'think',
  'sleep',
  'clock',
  'wait',
  'wait_tasks',
  'task_output',
  'command_status',
  'manage_task',
  'kill_task',
  'task_get',
  'get_goal',
  'create_goal',
  'update_goal',
  'delegate_task',
  'orchestrator_capabilities',
  'task_status',
  'list_mcp_resources',
  'read_mcp_resource',
  'search_marketplace',
  'list_plugin_accounts',
  'list_subagent_models',
])

type TurnToolScope =
  | { kind: 'none' }
  | { kind: 'paths'; paths: string[] }
  | { kind: 'unbounded' }

function stripBenignRedirections(command: string): string {
  return command
    .replace(/\b[12]>&[12]\b/g, ' ')
    .replace(/(?:&|[12])?>\s*(?:\/dev\/null|\$null)\b/gi, ' ')
}

function splitShellSegments(input: string): string[][] | null {
  const segments: string[][] = []
  let tokens: string[] = []
  let token = ''
  let quote: '"' | "'" | null = null

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i]!
    if (quote) {
      if (ch === '\\' && quote === '"' && i + 1 < input.length) {
        token += input[i + 1]!
        i += 1
        continue
      }
      if (ch === quote) quote = null
      else token += ch
      continue
    }
    if (ch === '"' || ch === "'") {
      quote = ch
      continue
    }
    if (ch === '\\' && i + 1 < input.length) {
      token += input[i + 1]!
      i += 1
      continue
    }
    if (/\s/.test(ch)) {
      if (token) {
        tokens.push(token)
        token = ''
      }
      continue
    }
    if (ch === ';') {
      if (token) {
        tokens.push(token)
        token = ''
      }
      if (tokens.length) {
        segments.push(tokens)
        tokens = []
      }
      continue
    }
    if (ch === '|') {
      if (input[i + 1] === '|') i += 1
      if (token) {
        tokens.push(token)
        token = ''
      }
      if (tokens.length) {
        segments.push(tokens)
        tokens = []
      }
      continue
    }
    if (ch === '&') {
      if (input[i + 1] === '&') {
        i += 1
        if (token) {
          tokens.push(token)
          token = ''
        }
        if (tokens.length) {
          segments.push(tokens)
          tokens = []
        }
        continue
      }
      return null
    }
    token += ch
  }
  if (quote) return null
  if (token) tokens.push(token)
  if (tokens.length) segments.push(tokens)
  return segments
}

const READONLY_HEADS = new Set([
  'cd', 'pushd', 'popd', 'set-location', 'chcp',
  'rg', 'grep', 'egrep', 'fgrep', 'ag', 'ls', 'dir', 'pwd', 'whoami',
  'which', 'where', 'type', 'cat', 'head', 'tail', 'wc', 'stat', 'file',
  'echo', 'true', 'false',
  'get-childitem', 'get-content', 'get-item', 'get-itemproperty', 'get-location',
  'select-string', 'select-object', 'where-object', 'measure-object',
  'format-table', 'format-list', 'out-string', 'write-output', 'test-path',
])

const READONLY_GIT_SUBCOMMANDS = new Set([
  'status', 'diff', 'diff-tree', 'diff-index', 'diff-files', 'log', 'show',
  'grep', 'ls-files', 'ls-tree', 'rev-parse', 'rev-list', 'shortlog',
  'describe', 'blame', 'cat-file', 'for-each-ref', 'name-rev', 'merge-base', 'version',
])

function hasMutatingFlag(args: readonly string[]): boolean {
  return args.some(
    (arg) =>
      arg === '--fix'
      || arg === '-u'
      || arg === '--update'
      || arg === '--update-snapshots'
      || arg === '--write'
      || arg === '-w'
      || arg === '--in-place'
      || arg === '-i'
      || arg.startsWith('--output')
      || arg.startsWith('--out'),
  )
}

function isReadonlyScriptName(script: string): boolean {
  const lower = script.toLowerCase()
  if (/generate|sync|write|fix|format|fmt|build/.test(lower)) return false
  return (
    lower === 'test'
    || lower.startsWith('test:')
    || lower === 'typecheck'
    || lower.startsWith('typecheck:')
    || lower === 'lint'
    || lower.startsWith('lint:')
    || lower === 'check'
    || lower.endsWith(':check')
  )
}

function isNonMutatingSegment(tokens: readonly string[]): boolean {
  let idx = 0
  while (idx < tokens.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(tokens[idx]!)) idx += 1
  if (idx >= tokens.length) return true
  const rawHead = tokens[idx]!.split(/[/\\]/).pop()!.toLowerCase().replace(/\.(?:exe|cmd|ps1)$/, '')
  const rest = tokens.slice(idx + 1)

  if (READONLY_HEADS.has(rawHead)) return true

  if (rawHead === 'git') {
    for (let i = 0; i < rest.length; i += 1) {
      const tok = rest[i]!
      if (tok === '-C' || tok === '-c' || tok === '--git-dir' || tok === '--work-tree') {
        i += 1
        continue
      }
      if (tok.startsWith('-')) continue
      const subArgs = rest.slice(i + 1)
      if (READONLY_GIT_SUBCOMMANDS.has(tok)) {
        return !subArgs.some((a) => a.startsWith('--output'))
      }
      if (tok === 'branch') {
        return subArgs.every((a) => ['-a', '--all', '-r', '--remotes', '-v', '-vv', '--list', '--show-current'].includes(a))
      }
      return false
    }
    return false
  }

  if (rawHead === 'npx' || rawHead === 'bunx') {
    let sub = 0
    while (sub < rest.length && rest[sub]!.startsWith('-')) sub += 1
    return sub < rest.length && isNonMutatingSegment(rest.slice(sub))
  }

  if (rawHead === 'tsc' || rawHead === 'vue-tsc') {
    return rest.some((a) => /^--?noemit$/i.test(a))
  }
  if (rawHead === 'vitest' || rawHead === 'jest' || rawHead === 'pytest' || rawHead === 'pyright' || rawHead === 'mypy') {
    return !hasMutatingFlag(rest)
  }
  if (rawHead === 'ruff') {
    return rest[0] === 'check' && !hasMutatingFlag(rest)
  }
  if (rawHead === 'eslint' || rawHead === 'oxlint') {
    return !hasMutatingFlag(rest)
  }
  if (rawHead === 'biome') {
    return ['check', 'lint', 'ci'].includes(rest[0] ?? '') && !hasMutatingFlag(rest)
  }
  if (rawHead === 'node') {
    return rest.some((a) => a === '--test' || a === '--check' || a === '-v' || a === '--version') && !hasMutatingFlag(rest)
  }
  if (rawHead === 'cargo') {
    const sub = rest.find((a) => !a.startsWith('-'))
    if (sub && ['check', 'test', 'bench', 'metadata', 'tree', 'version', 'clippy'].includes(sub)) {
      return !hasMutatingFlag(rest)
    }
    if (sub === 'fmt') return rest.includes('--check')
    return false
  }
  if (rawHead === 'go') {
    return ['test', 'vet', 'version'].includes(rest[0] ?? '') && !hasMutatingFlag(rest)
  }
  if (rawHead === 'npm' || rawHead === 'pnpm' || rawHead === 'yarn' || rawHead === 'bun') {
    if (hasMutatingFlag(rest)) return false
    for (let i = 0; i < rest.length; i += 1) {
      const tok = rest[i]!
      if (['-C', '--prefix', '--dir', '--filter', '-w', '--workspace'].includes(tok)) {
        i += 1
        continue
      }
      if (tok.startsWith('-')) continue
      if (tok === 'test' || tok === 't') return true
      if (tok === 'run' || tok === 'run-script') {
        return Boolean(rest[i + 1]) && isReadonlyScriptName(rest[i + 1]!)
      }
      return isReadonlyScriptName(tok)
    }
    return false
  }
  return false
}

export function isNonMutatingShellCommand(raw: string): boolean {
  const trimmed = raw.trim()
  if (!trimmed || trimmed.includes('\n') || trimmed.includes('\r')) return false
  const clean = stripBenignRedirections(trimmed)
  if (clean.includes('>') || clean.includes('<') || clean.includes('`') || clean.includes('$(')) return false
  const segments = splitShellSegments(clean)
  return Boolean(segments && segments.length > 0 && segments.every(isNonMutatingSegment))
}

function collectPathsFromMap(map: Record<string, unknown>, out: Set<string>): void {
  for (const key of [
    'path', 'Path', 'file_path', 'filePath', 'notebook_path', 'notebookPath',
    'target_file', 'TargetFile', 'relative_path', 'relativePath',
    'AbsolutePath', 'absolute_path', 'source', 'src', 'from', 'old_path', 'oldPath',
    'destination', 'dest', 'to', 'new_path', 'newPath', 'move_path', 'movePath',
    'resolvedPath', 'resolved_path',
  ]) {
    const val = asString(map[key]).trim()
    if (val) out.add(cleanDisplayPath(val))
  }
  if (Array.isArray(map.paths)) {
    for (const p of map.paths) {
      if (typeof p === 'string' && p.trim()) out.add(cleanDisplayPath(p))
    }
  }
  if (Array.isArray(map.changes)) {
    for (const c of map.changes) {
      const obj = asObject(c)
      if (!obj) continue
      collectPathsFromMap(obj, out)
      const kindObj = asObject(obj.kind)
      if (kindObj) collectPathsFromMap(kindObj, out)
    }
  }
  if (Array.isArray(map.files)) {
    for (const f of map.files) {
      const obj = asObject(f)
      if (!obj || asString(obj.operation) === 'noop') continue
      collectPathsFromMap(obj, out)
    }
  }
  if (Array.isArray(map.diffBlocks)) {
    for (const block of map.diffBlocks) {
      const obj = asObject(block)
      if (!obj) continue
      collectPathsFromMap(obj, out)
    }
  }
  for (const key of ['patch', 'input', 'diff']) {
    const patch = asString(map[key])
    if (!patch || (!patch.includes('*** ') && !patch.includes('+++ b/'))) continue
    for (const line of patch.split('\n')) {
      const trimmed = line.trim()
      for (const prefix of ['*** Update File: ', '*** Add File: ', '*** Delete File: ', '*** Move to: ']) {
        if (trimmed.startsWith(prefix)) {
          const p = cleanDisplayPath(trimmed.slice(prefix.length))
          if (p) out.add(p)
        }
      }
      for (const prefix of ['--- a/', '+++ b/']) {
        if (trimmed.startsWith(prefix)) {
          const p = cleanDisplayPath((trimmed.slice(prefix.length).split('\t')[0] ?? '').trim())
          if (p && p !== '/dev/null') out.add(p)
        }
      }
    }
  }
}

function classifyTurnToolScope(toolCalls: readonly ToolCallRecord[]): TurnToolScope {
  const paths = new Set<string>()
  let hadFileTools = false
  let unbounded = false

  for (const call of toolCalls) {
    const status = normalizeToolCallStatus(call.status)
    if (status === 'error' || status === 'pending') continue

    const rawName = toolRecordRawName(call)
    if (call.source === 'native' && (rawName === 'user_steer' || rawName === 'user_follow_up')) continue
    if (kivioMcpInvocation(call)) continue
    const server = asString(call.server_name || call.serverName || call.server_id || call.serverId)
    if (/^(?:kivio-server|kivio)$/i.test(server) || /^mcp[_-]+kivio/i.test(rawName)) continue

    const structured = asObject(call.structured_content ?? call.structuredContent)
    if (structured && !asObject(structured.toolDraft)) {
      if (structured.ok === false || structured.targetTouched === false || structured.target_touched === false || structured.operation === 'noop') {
        continue
      }
    }

    const canonical = canonicalToolName(call)
    const args = toolDisplayArguments(call)

    const hasStructuredFileDelta = Boolean(
      structured
      && !asObject(structured.toolDraft)
      && (
        Array.isArray(structured.files)
        || Array.isArray(structured.diffBlocks)
        || ((typeof structured.additions === 'number' || typeof structured.removals === 'number' || typeof structured.diff === 'string')
          && firstNonEmptyString(structured.resolvedPath, structured.resolved_path, structured.path, structured.filePath, structured.file_path))
      ),
    )

    if (hasStructuredFileDelta || EXPLICIT_FILE_CANONICAL_NAMES.has(canonical)) {
      hadFileTools = true
      const beforeSize = paths.size
      if (structured && !asObject(structured.toolDraft)) collectPathsFromMap(structured, paths)
      if (args) collectPathsFromMap(args, paths)
      if (paths.size === beforeSize) {
        unbounded = true
      }
      continue
    }

    if (NON_MUTATING_CANONICAL_NAMES.has(canonical)) continue

    if (SHELL_CANONICAL_NAMES.has(canonical)) {
      const cmd = firstNonEmptyString(args?.command, args?.CommandLine, args?.commandLine, args?.command_line, args?.cmd)
      if (cmd && isNonMutatingShellCommand(cmd)) continue
      if (isAcpToolCall(call) && !cmd && isNonMutatingShellCommand(rawName)) continue
      unbounded = true
      continue
    }

    unbounded = true
  }

  if (unbounded) return { kind: 'unbounded' }
  if (hadFileTools) return { kind: 'paths', paths: [...paths] }
  return { kind: 'none' }
}

// ---------------------------------------------------------------------------
// Tool-Call Patch Synthesis Fallback (non-Git directories & historical turns)
// ---------------------------------------------------------------------------

function countUnifiedDiffLines(diff: string): { additions: number; deletions: number } {
  let additions = 0
  let deletions = 0
  for (const line of diff.split('\n')) {
    if (line.startsWith('+++') || line.startsWith('---')) continue
    if (line.startsWith('+')) additions += 1
    else if (line.startsWith('-')) deletions += 1
  }
  return { additions, deletions }
}

function ensureUnifiedDiffHeader(path: string, status: TurnFileStatus, diff: string): string {
  const clean = diff.replace(/\\\\\?\\/g, '').trim()
  if (!clean) return ''
  if (clean.startsWith('diff --git ')) return clean
  const before = status === 'A' ? '/dev/null' : `a/${path}`
  const after = status === 'D' ? '/dev/null' : `b/${path}`
  if (clean.startsWith('--- ')) {
    return `diff --git a/${path} b/${path}\n${clean}`
  }
  return `diff --git a/${path} b/${path}\n--- ${before}\n+++ ${after}\n${clean}`
}

function synthesizePairPatch(
  path: string,
  status: TurnFileStatus,
  pairs: ReadonlyArray<{ oldText: string; newText: string }>,
): { additions: number; deletions: number; patch: string } {
  let additions = 0
  let deletions = 0
  const hunks: string[] = []
  for (const pair of pairs) {
    const oldLines = pair.oldText ? (pair.oldText.endsWith('\n') ? pair.oldText.slice(0, -1) : pair.oldText).split('\n') : []
    const newLines = pair.newText ? (pair.newText.endsWith('\n') ? pair.newText.slice(0, -1) : pair.newText).split('\n') : []
    if (oldLines.length === 0 && newLines.length === 0) continue
    deletions += oldLines.length
    additions += newLines.length
    const body = [
      `@@ -${oldLines.length ? 1 : 0},${oldLines.length} +${newLines.length ? 1 : 0},${newLines.length} @@`,
      ...oldLines.map((line) => `-${line}`),
      ...newLines.map((line) => `+${line}`),
    ].join('\n')
    hunks.push(body)
  }
  if (hunks.length === 0) return { additions: 0, deletions: 0, patch: '' }
  const before = status === 'A' ? '/dev/null' : `a/${path}`
  const after = status === 'D' ? '/dev/null' : `b/${path}`
  const patch = `diff --git a/${path} b/${path}\n--- ${before}\n+++ ${after}\n${hunks.join('\n')}`
  return { additions, deletions, patch }
}

interface RawFileDelta {
  path: string
  status: TurnFileStatus
  additions: number
  deletions: number
  patch: string
}

function extractToolFileDeltas(toolCall: ToolCallRecord): RawFileDelta[] {
  if (normalizeToolCallStatus(toolCall.status) !== 'completed') return []
  if (toolCall.sensitive) return []

  const structured = asObject(toolCall.structured_content ?? toolCall.structuredContent)
  if (structured && !asObject(structured.toolDraft)) {
    if (structured.ok === false || structured.targetTouched === false || structured.target_touched === false) {
      return []
    }
    const structuredFiles = Array.isArray(structured.files) ? structured.files : null
    if (structuredFiles && structuredFiles.length > 0) {
      const topDiff = structuredFiles.length === 1 ? asString(structured.diff) : ''
      const out: RawFileDelta[] = []
      for (const rawFile of structuredFiles) {
        const entry = asObject(rawFile)
        if (!entry) continue
        const op = asString(entry.operation)
        if (op === 'noop') continue
        const path = cleanDisplayPath(asString(entry.path))
        if (!path) continue
        const status = normalizeStatus(op)
        const additions = asNumber(entry.additions)
        const deletions = asNumber(entry.removals ?? entry.deletions)
        const rawDiff = asString(entry.diff) || topDiff
        out.push({
          path,
          status,
          additions,
          deletions,
          patch: ensureUnifiedDiffHeader(path, status, rawDiff),
        })
      }
      if (out.length > 0) return out
    }
    if (Array.isArray(structured.diffBlocks) && structured.diffBlocks.length > 0) {
      const out: RawFileDelta[] = []
      for (const item of structured.diffBlocks) {
        const block = asObject(item)
        if (!block || (block.type && block.type !== 'diff')) continue
        const blockPath = cleanDisplayPath(firstNonEmptyString(block.path, block.filePath))
        if (!blockPath) continue
        const explicitPatch = firstNonEmptyString(block.patch, block.diff)
        if (explicitPatch) {
          const counts = countUnifiedDiffLines(explicitPatch)
          out.push({
            path: blockPath,
            status: 'M',
            additions: counts.additions,
            deletions: counts.deletions,
            patch: ensureUnifiedDiffHeader(blockPath, 'M', explicitPatch),
          })
        } else {
          const oldText = asString(block.oldText ?? block.old_text)
          const newText = asString(block.newText ?? block.new_text)
          const built = synthesizePairPatch(blockPath, 'M', [{ oldText, newText }])
          out.push({ path: blockPath, status: 'M', ...built })
        }
      }
      if (out.length > 0) return out
    }
    const singlePath = cleanDisplayPath(firstNonEmptyString(
      structured.resolvedPath,
      structured.resolved_path,
      structured.filePath,
      structured.file_path,
      structured.path,
    ))
    const singleDiff = firstNonEmptyString(structured.diff, structured.patch)
    if (singlePath && (typeof structured.additions === 'number' || typeof structured.removals === 'number' || Boolean(singleDiff))) {
      const op = asString(structured.operation)
      if (op === 'noop') return []
      const status = normalizeStatus(op)
      const hasCounts = typeof structured.additions === 'number' || typeof structured.removals === 'number'
      const diffCounts = !hasCounts && singleDiff ? countUnifiedDiffLines(singleDiff) : null
      return [{
        path: singlePath,
        status,
        additions: hasCounts ? asNumber(structured.additions) : (diffCounts?.additions ?? 0),
        deletions: hasCounts ? asNumber(structured.removals) : (diffCounts?.deletions ?? 0),
        patch: ensureUnifiedDiffHeader(singlePath, status, singleDiff),
      }]
    }
  }

  const name = canonicalToolName(toolCall)
  if (!['write', 'write_file', 'edit', 'edit_file', 'delete'].includes(name)) return []
  const args = toolDisplayArguments(toolCall)
  const path = cleanDisplayPath(firstNonEmptyString(
    args?.path,
    args?.Path,
    args?.file_path,
    args?.filePath,
    args?.notebook_path,
    args?.notebookPath,
    args?.target_file,
    args?.relative_path,
    args?.relativePath,
  ))
  if (!path) return []

  if (name === 'delete') {
    return [{
      path,
      status: 'D',
      additions: 0,
      deletions: 0,
      patch: `diff --git a/${path} b/${path}\ndeleted file mode 100644\n--- a/${path}\n+++ /dev/null`,
    }]
  }

  if (name === 'write' || name === 'write_file') {
    const content = firstNonEmptyString(args?.content, args?.Content, args?.CodeContent, args?.text)
    if (!content) {
      return [{ path, status: 'M', additions: 0, deletions: 0, patch: '' }]
    }
    const built = synthesizePairPatch(path, 'M', [{ oldText: '', newText: content }])
    return [{ path, status: 'M', additions: countLines(content), deletions: 0, patch: built.patch }]
  }

  const edits = Array.isArray(args?.edits)
    ? args.edits
    : Array.isArray(args?.ReplacementChunks)
      ? args.ReplacementChunks
      : null
  if (edits) {
    const pairs = edits
      .map(asObject)
      .filter((item): item is Record<string, unknown> => Boolean(item))
      .map((item) => ({
        oldText: asString(item.old_string ?? item.oldString ?? item.oldText ?? item.old_text ?? item.TargetContent ?? item.Target),
        newText: asString(item.new_string ?? item.newString ?? item.newText ?? item.new_text ?? item.ReplacementContent ?? item.Replacement),
      }))
      .filter((pair) => pair.oldText || pair.newText)
    const built = synthesizePairPatch(path, 'M', pairs)
    return [{ path, status: 'M', ...built }]
  }

  const oldText = asString(args?.old_string ?? args?.oldString ?? args?.oldText ?? args?.old_str ?? args?.TargetContent ?? args?.Target)
  const newText = asString(args?.new_string ?? args?.newString ?? args?.newText ?? args?.new_str ?? args?.ReplacementContent ?? args?.Replacement ?? args?.new_source)
  if (oldText || newText) {
    const built = synthesizePairPatch(path, 'M', [{ oldText, newText }])
    return [{ path, status: 'M', ...built }]
  }

  return [{ path, status: 'M', additions: 0, deletions: 0, patch: '' }]
}

export function deriveTurnChangesFromToolCalls(toolCalls: readonly ToolCallRecord[]): TurnChangesView | null {
  if (!toolCalls.length) return null
  const byPath = new Map<string, {
    path: string
    status: TurnFileStatus
    additions: number
    deletions: number
    patches: string[]
  }>()

  for (const call of toolCalls) {
    for (const delta of extractToolFileDeltas(call)) {
      const existing = byPath.get(delta.path)
      if (!existing) {
        byPath.set(delta.path, {
          path: delta.path,
          status: delta.status,
          additions: delta.additions,
          deletions: delta.deletions,
          patches: delta.patch ? [delta.patch] : [],
        })
        continue
      }
      if (existing.status === 'A' && delta.status === 'D') {
        byPath.delete(delta.path)
        continue
      }
      if (delta.status === 'D') {
        existing.status = 'D'
      } else if (existing.status === 'D' && (delta.status === 'A' || delta.status === 'M')) {
        existing.status = 'M'
      }
      existing.additions += delta.additions
      existing.deletions += delta.deletions
      if (delta.patch) existing.patches.push(delta.patch)
    }
  }

  if (byPath.size === 0) return null

  const files: TurnChangedFileItem[] = []
  const patches: string[] = []
  let totalAdditions = 0
  let totalDeletions = 0

  for (const entry of byPath.values()) {
    const { basename, directory } = splitDisplayPath(entry.path)
    totalAdditions += entry.additions
    totalDeletions += entry.deletions
    files.push({
      path: entry.path,
      basename,
      directory,
      status: entry.status,
      additions: entry.additions,
      deletions: entry.deletions,
      binary: false,
    })
    if (entry.patches.length > 0) {
      const latest = entry.patches[entry.patches.length - 1]!
      if (entry.patches.length === 1) {
        patches.push(latest)
      } else {
        const mergedBody = entry.patches
          .map((patch, idx) => {
            if (idx === 0) return patch
            const lines = patch.split('\n')
            const firstHunk = lines.findIndex((line) => line.startsWith('@@'))
            return (firstHunk >= 0 ? lines.slice(firstHunk) : lines).join('\n')
          })
          .filter(Boolean)
          .join('\n')
        patches.push(mergedBody)
      }
    }
  }

  return {
    totalFiles: files.length,
    additions: totalAdditions,
    deletions: totalDeletions,
    files,
    truncated: false,
    fallbackPatch: patches.length > 0 ? patches.join('\n') : undefined,
  }
}

/**
 * Resolve the file-change summary for a settled assistant message.
 * - When backend `turn_diff` exists, it is authoritative (including `totalFiles === 0`
 *   when edits within the turn were reverted back to the baseline -> returns `null`),
 *   and is cross-checked against recorded `tool_calls` so legacy unscoped snapshots never
 *   attribute unrelated workspace edits to read-only or single-file turns.
 * - When `turn_diff` is absent (non-Git directories, multi-model arms, or historical
 *   conversations), falls back to aggregating completed file-writing tool calls.
 */
export function resolveTurnChanges(message: ChatMessage): TurnChangesView | null {
  if (message.role !== 'assistant') return null
  const persisted = message.turn_diff ?? message.turnDiff
  const rawToolCalls = message.tool_calls ?? message.toolCalls

  if (persisted != null) {
    const view = fromPersistedSummary(persisted)
    if (!view) return null
    if (!Array.isArray(rawToolCalls)) return view

    if (rawToolCalls.length === 0) {
      const outcome = message.stream_outcome ?? message.streamOutcome
      const hasRunMeta = Boolean(message.run_entry ?? message.runEntry) || (outcome != null && outcome !== 'completed')
      return hasRunMeta ? null : view
    }

    const scope = classifyTurnToolScope(rawToolCalls)
    if (scope.kind === 'none') return null
    if (scope.kind === 'unbounded') return view

    const matchedFiles = view.files.filter((file) =>
      scope.paths.some(
        (candidate) =>
          pathsReferToSameFile(file.path, candidate)
          || (file.oldPath ? pathsReferToSameFile(file.oldPath, candidate) : false),
      ),
    )
    if (matchedFiles.length === 0) return null
    if (matchedFiles.length === view.files.length && view.totalFiles === view.files.length) {
      return view
    }
    return {
      totalFiles: matchedFiles.length,
      additions: matchedFiles.reduce((sum, f) => sum + f.additions, 0),
      deletions: matchedFiles.reduce((sum, f) => sum + f.deletions, 0),
      files: matchedFiles,
      truncated: view.truncated,
      diffId: view.diffId,
      scopedPatchPaths: true,
    }
  }

  return deriveTurnChangesFromToolCalls(rawToolCalls ?? [])
}

export function collectConversationTurnChanges(
  messages: readonly ChatMessage[] | undefined,
): ConversationTurnChangesItem[] {
  if (!messages?.length) return []
  const items: ConversationTurnChangesItem[] = []
  let assistantTurnOrdinal = 0
  for (const msg of messages) {
    if (msg.role !== 'assistant') continue
    if (msg.irc_message ?? msg.ircMessage) continue
    assistantTurnOrdinal += 1
    const changes = resolveTurnChanges(msg)
    if (!changes) continue
    items.push({
      messageId: msg.id,
      turnIndex: assistantTurnOrdinal,
      timestamp: msg.timestamp,
      changes,
    })
  }
  return items
}

// ---------------------------------------------------------------------------
// Compacted Directory Tree Builder
// ---------------------------------------------------------------------------

interface MutableDirNode {
  name: string
  path: string
  additions: number
  deletions: number
  fileCount: number
  directories: Map<string, MutableDirNode>
  files: TurnChangesTreeFileNode[]
}

let treeCollator: Intl.Collator | undefined

function compareTreeNames(a: { name: string }, b: { name: string }): number {
  treeCollator ??= new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })
  return treeCollator.compare(a.name, b.name)
}

function compactDirectoryChain(node: TurnChangesTreeDirectoryNode): TurnChangesTreeDirectoryNode {
  let current = node
  while (current.children.length === 1 && current.children[0]?.kind === 'directory') {
    const child = current.children[0]
    current = {
      kind: 'directory',
      name: `${current.name}/${child.name}`,
      path: child.path,
      additions: child.additions,
      deletions: child.deletions,
      fileCount: child.fileCount,
      children: child.children,
    }
  }
  return current
}

function finalizeDirectory(dir: MutableDirNode): TurnChangesTreeNode[] {
  const dirs = Array.from(dir.directories.values())
    .sort(compareTreeNames)
    .map<TurnChangesTreeDirectoryNode>((sub) =>
      compactDirectoryChain({
        kind: 'directory',
        name: sub.name,
        path: sub.path,
        additions: sub.additions,
        deletions: sub.deletions,
        fileCount: sub.fileCount,
        children: finalizeDirectory(sub),
      }),
    )
  const files = [...dir.files].sort(compareTreeNames)
  return [...dirs, ...files]
}

export function buildTurnChangesTree(files: readonly TurnChangedFileItem[]): TurnChangesTreeNode[] {
  const root: MutableDirNode = {
    name: '',
    path: '',
    additions: 0,
    deletions: 0,
    fileCount: 0,
    directories: new Map(),
    files: [],
  }

  for (const file of files) {
    const segments = file.path.split('/').filter((seg) => seg.length > 0)
    if (segments.length === 0) continue
    const fileName = segments[segments.length - 1]!
    const ancestors: MutableDirNode[] = [root]
    let current = root

    for (const seg of segments.slice(0, -1)) {
      const nextPath = current.path ? `${current.path}/${seg}` : seg
      let child = current.directories.get(seg)
      if (!child) {
        child = {
          name: seg,
          path: nextPath,
          additions: 0,
          deletions: 0,
          fileCount: 0,
          directories: new Map(),
          files: [],
        }
        current.directories.set(seg, child)
      }
      current = child
      ancestors.push(current)
    }

    current.files.push({
      kind: 'file',
      name: fileName,
      path: segments.join('/'),
      file,
    })
    for (const ancestor of ancestors) {
      ancestor.additions += file.additions
      ancestor.deletions += file.deletions
      ancestor.fileCount += 1
    }
  }

  return finalizeDirectory(root)
}
