import { chatApi } from './api'
import { canonicalToolName, toolDisplayArguments } from './segments'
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
}

const PATCH_CACHE_LIMIT = 64
const turnPatchCache = new Map<string, string>()

export function clearTurnPatchCache(): void {
  turnPatchCache.clear()
}

export async function loadTurnChangesPatch(
  conversationId: string | null | undefined,
  changes: TurnChangesView,
): Promise<string> {
  if (changes.diffId && conversationId) {
    const key = `${conversationId}:${changes.diffId}`
    const cached = turnPatchCache.get(key)
    if (cached !== undefined) return cached
    const patch = await chatApi.getTurnDiff(conversationId, changes.diffId)
    turnPatchCache.set(key, patch)
    if (turnPatchCache.size > PATCH_CACHE_LIMIT) {
      const oldest = turnPatchCache.keys().next().value
      if (oldest) turnPatchCache.delete(oldest)
    }
    return patch
  }
  return changes.fallbackPatch ?? ''
}

function cleanDisplayPath(raw: string): string {
  return raw
    .replace(/^(\\\\\?\\|\/\/\?\/)/, '')
    .replace(/\\/g, '/')
    .replace(/^\.\//, '')
    .trim()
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

function fromPersistedSummary(summary: TurnDiffSummary): TurnChangesView | null {
  if (summary.totalFiles <= 0 || summary.files.length === 0) return null
  const files: TurnChangedFileItem[] = summary.files.map((file: TurnDiffFile) => {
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
  })
  return {
    totalFiles: summary.totalFiles,
    additions: summary.additions,
    deletions: summary.deletions,
    files,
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
    const singlePath = cleanDisplayPath(firstNonEmptyString(structured.resolvedPath, structured.resolved_path, structured.path))
    if (singlePath && (typeof structured.additions === 'number' || typeof structured.removals === 'number' || typeof structured.diff === 'string')) {
      const op = asString(structured.operation)
      if (op === 'noop') return []
      const status = normalizeStatus(op)
      return [{
        path: singlePath,
        status,
        additions: asNumber(structured.additions),
        deletions: asNumber(structured.removals),
        patch: ensureUnifiedDiffHeader(singlePath, status, asString(structured.diff)),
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
        oldText: asString(item.old_string ?? item.oldText ?? item.TargetContent ?? item.Target),
        newText: asString(item.new_string ?? item.newText ?? item.ReplacementContent ?? item.Replacement),
      }))
      .filter((pair) => pair.oldText || pair.newText)
    const built = synthesizePairPatch(path, 'M', pairs)
    return [{ path, status: 'M', ...built }]
  }

  const oldText = asString(args?.old_string ?? args?.old_str ?? args?.TargetContent ?? args?.Target)
  const newText = asString(args?.new_string ?? args?.new_str ?? args?.ReplacementContent ?? args?.Replacement)
  if (oldText || newText) {
    const built = synthesizePairPatch(path, 'M', [{ oldText, newText }])
    return [{ path, status: 'M', ...built }]
  }

  // ACP / imported records with path only (no content/diff payload)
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
      // Retain the latest full-file unified diff if structured, or join hunks under one file header
      const latest = entry.patches[entry.patches.length - 1]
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
 *   when edits within the turn were reverted back to the baseline -> returns `null`).
 * - When `turn_diff` is absent (non-Git directories, multi-model arms, or historical
 *   conversations), falls back to aggregating completed file-writing tool calls.
 */
export function resolveTurnChanges(message: ChatMessage): TurnChangesView | null {
  if (message.role !== 'assistant') return null
  const persisted = message.turn_diff ?? message.turnDiff
  if (persisted != null) {
    return fromPersistedSummary(persisted)
  }
  const toolCalls = message.tool_calls ?? message.toolCalls ?? []
  return deriveTurnChangesFromToolCalls(toolCalls)
}
