import type { ToolCallRecord } from './types'

export type CommandCheckStatus = 'passed' | 'failed' | 'pending' | 'skipped'

export interface CommandCheckItem {
  name: string
  status: CommandCheckStatus
  detail?: string
}

export interface AntigravityCommandResultView {
  backgroundTask?: {
    taskId: string
    fullTaskId: string
  }
  truncated: boolean
  earlierTruncated: boolean
  outputFilePath?: string
  imagePath?: string
  cwd?: string
  duration?: string
  exitCode?: number
  checks?: CommandCheckItem[]
  output: string
  rawSource: string
}

const BRAILLE_SPINNER_ONLY = /^[\s\u2800-\u28ff]+$/
const GH_CI_PR_COMMAND = /(?:^|[;&|])\s*gh\s+(?:pr|run|api\s+\S*\/actions\/)/

const FILE_URI_LINE = /file:\/\/\/[^\s"'<>]+/
const TRUNCATION_LINE = /^The tool's output was truncated due to being too long\.\s*(.*)$/
const TRUNCATION_PREVIEW_LINE = /^Here is a preview with the middle of the output truncated:\s*$/
const BACKGROUND_TASK_LINE = /^Tool is running as a background task with task id:\s*(\S+)\s*$/
const TASK_LOG_LINE = /^Task logs are available at:\s*(.+?)\s*$/
const DURATION_LINE = /^Duration:\s*(.+?)\s*$/
const EXIT_CODE_LINE = /^Command exited with code (-?\d+)\.\s*$/
const TIMESTAMP_META_LINE = /^(?:Created At|Completed At):\s*.+$/
const EARLIER_TRUNCATED_LINE = /^\[Earlier output truncated\]\s*$/

function objectValue(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null
}

/** Collapse `<uuid>/task-304` into `task-304` for compact labels while keeping non-UUID IDs intact. */
export function compactTaskId(taskId: string): string {
  const trimmed = taskId.trim()
  const match = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\/(.+)$/i.exec(trimmed)
  return match ? match[1] : trimmed
}

function stripAnsiEscapes(text: string): string {
  let out = ''
  let i = 0
  while (i < text.length) {
    if (text.charCodeAt(i) === 0x1b) {
      const next = text.charCodeAt(i + 1)
      if (next === 0x5b) { // '[' CSI
        i += 2
        while (i < text.length) {
          const code = text.charCodeAt(i)
          i += 1
          if (code >= 0x40 && code <= 0x7e) break
        }
        continue
      }
      if (next === 0x5d) { // ']' OSC
        i += 2
        while (i < text.length) {
          const code = text.charCodeAt(i)
          if (code === 0x07) {
            i += 1
            break
          }
          if (code === 0x1b && text.charCodeAt(i + 1) === 0x5c) {
            i += 2
            break
          }
          i += 1
        }
        continue
      }
      i += 2
      continue
    }
    out += text[i]
    i += 1
  }
  return out
}

/** Clean ANSI codes and `\r`-overwritten PTY spinner frames (e.g. `gh` Braille spinner) for legacy saved records. */
export function sanitizeCommandOutputText(raw: string): string {
  if (!raw) return ''
  const noAnsi = raw.includes('\u001b') ? stripAnsiEscapes(raw) : raw
  const normalized = noAnsi.replace(/\r\n/g, '\n')
  if (!normalized.includes('\r')) return normalized
  const trailingNewline = normalized.endsWith('\n')
  const body = trailingNewline ? normalized.slice(0, -1) : normalized
  const lines: string[] = []
  for (const line of body.split('\n')) {
    if (!line.includes('\r')) {
      lines.push(line)
      continue
    }
    const segments = line.split('\r')
    let chosen: string | undefined
    for (let i = segments.length - 1; i >= 0; i -= 1) {
      const seg = segments[i]
      if (seg.trim() && !BRAILLE_SPINNER_ONLY.test(seg)) {
        chosen = seg
        break
      }
    }
    if (chosen !== undefined) lines.push(chosen)
  }
  const joined = lines.join('\n')
  return trailingNewline && joined ? `${joined}\n` : joined
}

function fileUriToPath(text: string): string | undefined {
  const match = FILE_URI_LINE.exec(text)
  if (!match) return undefined
  const rawUri = match[0].replace(/[.,;)]+$/, '')
  const withoutScheme = rawUri.slice('file://'.length)
  let decoded = withoutScheme
  try {
    decoded = decodeURIComponent(withoutScheme)
  } catch {
    // Keep raw path when percent-encoding is partial.
  }
  // Windows file:///C:/... -> C:/...
  if (/^\/[a-zA-Z]:\//.test(decoded)) return decoded.slice(1)
  return decoded
}

function mapCheckStatus(raw: string): CommandCheckStatus | undefined {
  const value = raw.trim().toLowerCase()
  switch (value) {
    case 'success':
    case 'pass':
    case 'passed':
    case 'passing':
    case '✓':
      return 'passed'
    case 'failure':
    case 'fail':
    case 'failed':
    case 'failing':
    case 'error':
    case 'cancelled':
    case 'canceled':
    case 'timed_out':
    case 'startup_failure':
    case 'action_required':
    case 'x':
    case '✗':
      return 'failed'
    case 'pending':
    case 'in_progress':
    case 'queued':
    case 'waiting':
    case 'requested':
    case '*':
      return 'pending'
    case 'skipped':
    case 'neutral':
    case 'skipping':
    case '-':
      return 'skipped'
    default:
      return undefined
  }
}

function parseGhCheckLine(line: string): CommandCheckItem | null {
  const trimmed = line.trim()
  if (!trimmed) return null

  // `149830584227 browser-tests: completed/success` or `browser-tests: completed / failure | ...`
  const jobLine = /^(?:\d+\s+)?([^:\n]+?):\s*(completed|in_progress|queued|waiting|pending)\s*(?:\/\s*([a-z_]*))?(?:\s*\|\s*(.*))?$/i.exec(trimmed)
  if (jobLine) {
    const name = jobLine[1].trim()
    const rawState = jobLine[3]?.trim() || jobLine[2].trim()
    const status = mapCheckStatus(rawState)
    const detail = jobLine[4]?.trim() || undefined
    if (name && status) return { name, status, detail }
  }

  // `✓ Run Agent SDK (48737503488) completed with 'success'`
  const watchSummary = /^([✓✗X*])\s+Run\s+(.+?)\s+completed\s+with\s+'([^']+)'/i.exec(trimmed)
  if (watchSummary) {
    const status = mapCheckStatus(watchSummary[3]) ?? mapCheckStatus(watchSummary[1])
    if (status) return { name: watchSummary[2].trim(), status }
  }

  // Tab-separated `gh pr checks`: `Rust (macos-latest)\tpass\t3m12s\thttps://...`
  if (trimmed.includes('\t')) {
    const cols = trimmed.split('\t').map(col => col.trim()).filter(Boolean)
    if (cols.length >= 2) {
      const status = mapCheckStatus(cols[1])
      if (status) {
        const detail = cols.slice(2).filter(col => !/^https?:\/\//.test(col)).join(' · ') || undefined
        return { name: cols[0], status, detail }
      }
    }
  }

  // Symbol-prefixed `gh run view` / `gh pr checks`:
  // - `✓`/`✗` allow single- or multi-column lines
  // - `*` / `X` require either a second column (`  2m15s` / `  in_progress`) or `(ID 123)`
  //   so Markdown bullets like `* Fix login crash` in `gh pr view` bodies are never misclassified.
  const symbolLine = /^([✓✗X*])\s+(.+?)(?:\s{2,}(.+))?$/.exec(trimmed)
  if (symbolLine) {
    const marker = symbolLine[1]
    const status = mapCheckStatus(marker)
    const name = symbolLine[2].trim()
    const rawDetail = symbolLine[3]?.trim()
    const structured = Boolean(rawDetail) || /\(ID\s+\d+\)$/.test(name)
    if (status && name && !name.startsWith('Run ') && (marker === '✓' || marker === '✗' || structured)) {
      const detail = rawDetail && !/^https?:\/\//.test(rawDetail) ? rawDetail : undefined
      return { name, status, detail }
    }
  }

  return null
}

function extractGhChecks(output: string): CommandCheckItem[] | undefined {
  const items: CommandCheckItem[] = []
  for (const line of output.split('\n')) {
    const parsed = parseGhCheckLine(line)
    if (parsed) items.push(parsed)
  }
  return items.length > 0 ? items : undefined
}

function rawOutputExitCode(toolCall: ToolCallRecord): number | undefined {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const rawOutput = objectValue(structured?.rawOutput)
  const rawOutputMeta = objectValue(rawOutput?.metadata)
  const structuredMeta = objectValue(structured?.metadata)
  for (const code of [
    structured?.exitCode,
    structured?.exit_code,
    rawOutput?.exit_code,
    rawOutput?.exitCode,
    rawOutput?.exit,
    rawOutputMeta?.exit,
    rawOutputMeta?.exitCode,
    rawOutputMeta?.exit_code,
    structuredMeta?.exit,
    structuredMeta?.exitCode,
  ]) {
    if (typeof code === 'number' && Number.isInteger(code)) return code
  }
  return undefined
}

function localImagePathFromRawOutput(toolCall: ToolCallRecord): string | undefined {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const rawOutput = objectValue(structured?.rawOutput)
  const raw = typeof rawOutput?.imagePath === 'string' ? rawOutput.imagePath.trim() : ''
  if (!raw || raw.length > 2048) return undefined
  if (/^file:\/\//i.test(raw)) return fileUriToPath(raw)
  if (/^[a-z][a-z\d+.-]*:/i.test(raw) && !/^[a-z]:[\\/]/i.test(raw)) return undefined
  return raw
}

function commandWorkingDirectory(toolCall: ToolCallRecord): string | undefined {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const rawInput = objectValue(structured?.rawInput) ?? objectValue(structured?.args)
  const rawOutput = objectValue(structured?.rawOutput)
  for (const candidate of [
    rawInput?.Cwd,
    rawInput?.WorkingDirectory,
    rawInput?.working_dir,
    rawInput?.workingDir,
    rawInput?.cwd,
    rawOutput?.workingDir,
    rawOutput?.working_dir,
  ]) {
    if (typeof candidate === 'string' && candidate.trim()) return candidate.trim()
  }
  return undefined
}

function rawCommandText(toolCall: ToolCallRecord): string {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent)
  const rawOutput = objectValue(structured?.rawOutput)
  const fromRawOutput = [rawOutput?.output, rawOutput?.combinedOutput, rawOutput?.combined_output]
    .find((candidate): candidate is string => typeof candidate === 'string' && candidate.trim().length > 0) ?? ''
  const fromStored = toolCall.result_preview || toolCall.resultPreview || ''
  const fromDirect = typeof toolCall.result === 'string' ? toolCall.result
    : typeof toolCall.output === 'string' ? toolCall.output : ''
  const fromError = toolCall.error || ''
  return fromRawOutput || fromStored || fromDirect || fromError
}

const COMMAND_TOOL_NAMES = new Set(['bash', 'run_command', 'shell', 'powershell', 'manage_task'])

export function parseAntigravityCommandOutput(
  toolCall: ToolCallRecord,
  rawToolName: string,
  command?: unknown,
): AntigravityCommandResultView | null {
  if (toolCall.sensitive || toolCall.source !== 'external_cli') return null
  if (!COMMAND_TOOL_NAMES.has(rawToolName)) return null

  const rawSource = rawCommandText(toolCall)
  const exitFromStructured = rawOutputExitCode(toolCall)
  const imagePath = localImagePathFromRawOutput(toolCall)
  const cwd = commandWorkingDirectory(toolCall)
  const isGhCommand = typeof command === 'string' && GH_CI_PR_COMMAND.test(command)

  if (!rawSource.trim() && exitFromStructured === undefined && !imagePath) return null

  const cleaned = sanitizeCommandOutputText(rawSource)
  const hadTerminalEscapes = cleaned !== rawSource.replace(/\r\n/g, '\n')
  const lines = cleaned.split('\n')

  let truncated = false
  let earlierTruncated = false
  let outputFilePath: string | undefined
  let duration: string | undefined
  let exitCode: number | undefined = exitFromStructured
  let backgroundTask: { taskId: string; fullTaskId: string } | undefined
  let matchedEnvelope = exitFromStructured !== undefined || Boolean(imagePath)
  let bodyStart = 0
  let inTaskDescription = false

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i]
    const trimmed = line.trim()

    if (inTaskDescription) {
      if (TASK_LOG_LINE.test(trimmed) || trimmed === 'Log output:' || trimmed === 'Command output:') {
        inTaskDescription = false
      } else {
        bodyStart = i + 1
        continue
      }
    }

    if (!trimmed) {
      if (matchedEnvelope) bodyStart = i + 1
      continue
    }

    if (TIMESTAMP_META_LINE.test(trimmed)) {
      matchedEnvelope = true
      bodyStart = i + 1
      continue
    }

    const truncMatch = TRUNCATION_LINE.exec(trimmed)
    if (truncMatch) {
      matchedEnvelope = true
      truncated = true
      outputFilePath = outputFilePath ?? fileUriToPath(truncMatch[1])
      bodyStart = i + 1
      continue
    }

    if (TRUNCATION_PREVIEW_LINE.test(trimmed)) {
      matchedEnvelope = true
      truncated = true
      bodyStart = i + 1
      continue
    }

    const bgMatch = BACKGROUND_TASK_LINE.exec(trimmed)
    if (bgMatch) {
      matchedEnvelope = true
      backgroundTask = {
        fullTaskId: bgMatch[1],
        taskId: compactTaskId(bgMatch[1]),
      }
      bodyStart = i + 1
      continue
    }

    if (trimmed.startsWith('Task Description:')) {
      matchedEnvelope = true
      inTaskDescription = true
      bodyStart = i + 1
      continue
    }

    const taskLogMatch = TASK_LOG_LINE.exec(trimmed)
    if (taskLogMatch) {
      matchedEnvelope = true
      outputFilePath = outputFilePath ?? fileUriToPath(taskLogMatch[1])
      bodyStart = i + 1
      continue
    }

    const durationMatch = DURATION_LINE.exec(trimmed)
    if (durationMatch) {
      matchedEnvelope = true
      duration = durationMatch[1]
      bodyStart = i + 1
      continue
    }

    const exitMatch = EXIT_CODE_LINE.exec(trimmed)
    if (exitMatch) {
      matchedEnvelope = true
      exitCode = Number.parseInt(exitMatch[1], 10)
      bodyStart = i + 1
      continue
    }

    if (trimmed === 'Command output:' || trimmed === 'Log output:') {
      matchedEnvelope = true
      bodyStart = i + 1
      if (i + 1 < lines.length && EARLIER_TRUNCATED_LINE.test(lines[i + 1].trim())) {
        earlierTruncated = true
        bodyStart = i + 2
      }
      break
    }

    if (EARLIER_TRUNCATED_LINE.test(trimmed)) {
      matchedEnvelope = true
      earlierTruncated = true
      bodyStart = i + 1
      break
    }

    break
  }

  const isRichCommandOutput = hadTerminalEscapes
    || Boolean(cwd)
    || lines.length >= 3
    || cleaned.length > 120
    || (toolCall.status === 'error' && lines.length >= 2)

  if (!matchedEnvelope && !isGhCommand && !isRichCommandOutput) return null

  const output = lines.slice(bodyStart).join('\n').replace(/^\n+/, '').replace(/\n+$/, '')
  const checks = isGhCommand && output ? extractGhChecks(output) : undefined

  return {
    backgroundTask,
    truncated,
    earlierTruncated,
    outputFilePath,
    imagePath,
    cwd,
    duration,
    exitCode,
    checks,
    output,
    rawSource,
  }
}
