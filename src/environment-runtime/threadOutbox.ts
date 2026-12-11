import type { EnvironmentId } from './model'
import type { EnvironmentRpcSession } from './session'
import { isThreadConfirmedDeletedInShell, type ShellSnapshot } from './shellReducer'
import {
  shellCommandHistoryInvalidated,
  type EnvironmentShellStatus,
  type ShellCommandDispatch,
  type ShellCommandHistory,
} from './shellState'

export const THREAD_OUTBOX_MAX_RETRY_DELAY_MS = 16_000

export function threadOutboxRetryDelayMs(attempt: number): number {
  return Math.min(1_000 * 2 ** Math.max(0, attempt - 1), THREAD_OUTBOX_MAX_RETRY_DELAY_MS)
}

export type ThreadOutboxDeliveryAction = 'wait' | 'remove' | 'send'
export type ThreadFamilyReadState = 'pending' | 'settled'

/**
 * Decides whether a queued ThreadOutbox item should wait, be removed (already settled),
 * or be sent now:
 * - Queued thread creations MUST wait until `environmentConnected && shellStatus === 'live'`:
 *   an unsynchronized cached list can hide an already-delivered creation, causing duplicate creation!
 * - Non-creation commands respect the Partial-Snapshot Guard (`familyRead`): if a thread is absent
 *   from the trimmed shell (e.g. an idle subagent or >25 older settled thread), it waits until
 *   `familyRead === 'settled'` confirms deletion rather than dropping the user's message!
 */
export function resolveThreadOutboxDeliveryAction(input: {
  readonly isCreation: boolean
  readonly threadExists: boolean
  readonly shellStatus: EnvironmentShellStatus
  readonly environmentConnected: boolean
  readonly familyRead?: ThreadFamilyReadState
}): ThreadOutboxDeliveryAction {
  if (input.isCreation) {
    if (input.threadExists) {
      return 'remove'
    }
    return input.environmentConnected && input.shellStatus === 'live' ? 'send' : 'wait'
  }
  if (!input.threadExists) {
    return input.shellStatus === 'live' &&
      (input.familyRead === undefined || input.familyRead === 'settled')
      ? 'remove'
      : 'wait'
  }
  return input.environmentConnected ? 'send' : 'wait'
}

export function shouldRetryThreadOutboxDelivery(error: unknown): boolean {
  if (typeof error === 'object' && error !== null && '_tag' in error) {
    const tag = (error as { _tag: unknown })._tag
    if (tag === 'ConnectionBlockedError') return false
    if (tag === 'ConnectionTransientError') return true
  }
  const message =
    error instanceof Error
      ? error.message
      : typeof error === 'string'
        ? error
        : ''
  return /(?:network|timeout|disconnect|fetch|socket|offline|econnrefused|502|503|504)/i.test(
    message,
  )
}

export interface ThreadOutboxEntry {
  readonly commandId: string
  readonly environmentId: EnvironmentId
  readonly threadId: string
  readonly isCreation: boolean
  readonly cmd: string
  readonly args: Record<string, unknown>
  readonly createdAt: number
  readonly attempts: number
  readonly status: 'queued' | 'sending' | 'acknowledged' | 'failed'
  readonly resultSequence?: number
  readonly dispatched?: ShellCommandDispatch
  readonly lastError?: string
}

function generateCommandId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID()
  }
  return `cmd-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`
}

export class ThreadOutboxStore {
  private entries: ThreadOutboxEntry[] = []
  private readonly retryTimers = new Map<string, ReturnType<typeof setTimeout>>()
  private readonly listeners = new Set<() => void>()

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener)
    return () => {
      this.listeners.delete(listener)
    }
  }

  private notify(): void {
    for (const listener of this.listeners) listener()
  }

  getEntries(): ReadonlyArray<ThreadOutboxEntry> {
    return this.entries
  }

  enqueue(input: {
    readonly commandId?: string
    readonly environmentId: EnvironmentId
    readonly threadId: string
    readonly isCreation: boolean
    readonly cmd: string
    readonly args: Record<string, unknown>
  }): ThreadOutboxEntry {
    const commandId = input.commandId ?? generateCommandId()
    const existing = this.entries.find((e) => e.commandId === commandId)
    if (existing) return existing

    const entry: ThreadOutboxEntry = {
      commandId,
      environmentId: input.environmentId,
      threadId: input.threadId,
      isCreation: input.isCreation,
      cmd: input.cmd,
      args: input.args,
      createdAt: Date.now(),
      attempts: 0,
      status: 'queued',
    }
    this.entries = [...this.entries, entry]
    this.notify()
    return entry
  }

  remove(commandId: string): void {
    const timer = this.retryTimers.get(commandId)
    if (timer !== undefined) {
      clearTimeout(timer)
      this.retryTimers.delete(commandId)
    }
    const next = this.entries.filter((e) => e.commandId !== commandId)
    if (next.length === this.entries.length) return
    this.entries = next
    this.notify()
  }

  /**
   * Reconciles acknowledged receipts against shell sequence advancement & snapshot rewinds:
   * - If `snapshot.snapshotSequence >= entry.resultSequence` and not invalidated, removes the receipt.
   * - If `shellCommandHistoryInvalidated` detects a snapshot rewind before the receipt landed in
   *   the authoritative snapshot, re-queues the entry (`status: 'queued'`) with the same `commandId`
   *   so the server's `CommandReceiptStore` replays or executes idempotently!
   */
  reconcileWithShell(input: {
    readonly environmentId: EnvironmentId
    readonly snapshot: ShellSnapshot | null
    readonly removedAt: ReadonlyMap<string, number>
    readonly shellStatus: EnvironmentShellStatus
    readonly commandHistory?: ShellCommandHistory
  }): void {
    let changed = false
    const next: ThreadOutboxEntry[] = []

    for (const entry of this.entries) {
      if (entry.environmentId !== input.environmentId) {
        next.push(entry)
        continue
      }

      if (entry.status === 'acknowledged') {
        if (shellCommandHistoryInvalidated(entry.dispatched, input.commandHistory)) {
          next.push({
            ...entry,
            status: 'queued',
            dispatched: undefined,
            resultSequence: undefined,
          })
          changed = true
          continue
        }
        if (
          input.snapshot &&
          entry.resultSequence !== undefined &&
          input.snapshot.snapshotSequence >= entry.resultSequence
        ) {
          changed = true
          continue
        }
      }

      next.push(entry)
    }

    if (changed) {
      this.entries = next
      this.notify()
    }
  }

  async flushEnvironment(input: {
    readonly environmentId: EnvironmentId
    readonly session: EnvironmentRpcSession | null
    readonly snapshot: ShellSnapshot | null
    readonly removedAt: ReadonlyMap<string, number>
    readonly shellStatus: EnvironmentShellStatus
    readonly commandHistory?: ShellCommandHistory
    readonly directThreadReadStatus?: (threadId: string) => 'pending' | 'found' | 'settled-missing' | undefined
  }): Promise<void> {
    this.reconcileWithShell(input)
    const connected = input.session !== null

    for (const entry of [...this.entries]) {
      if (entry.environmentId !== input.environmentId || entry.status !== 'queued') continue

      const inSnapshot =
        input.snapshot?.threads.some((t) => t.id === entry.threadId) === true ||
        input.snapshot?.archivedThreads.some((t) => t.id === entry.threadId) === true
      const directStatus = input.directThreadReadStatus?.(entry.threadId)
      const confirmedDeleted = isThreadConfirmedDeletedInShell({
        snapshot: input.snapshot,
        removedAt: input.removedAt,
        threadId: entry.threadId,
        directReadStatus: directStatus,
      })
      const threadExists = inSnapshot || directStatus === 'found'
      const familyRead: ThreadFamilyReadState | undefined = entry.isCreation
        ? undefined
        : confirmedDeleted
          ? 'settled'
          : 'pending'

      const action = resolveThreadOutboxDeliveryAction({
        isCreation: entry.isCreation,
        threadExists,
        shellStatus: input.shellStatus,
        environmentConnected: connected,
        familyRead,
      })

      if (action === 'remove') {
        this.remove(entry.commandId)
        continue
      }
      if (action === 'wait' || !input.session) {
        continue
      }

      const activeSession = input.session
      const attemptNum = entry.attempts + 1
      this.updateEntry(entry.commandId, { status: 'sending', attempts: attemptNum })

      try {
        const res = await activeSession.invokeRpc<Record<string, unknown> | null>(
          entry.cmd,
          entry.args,
          { commandId: entry.commandId },
        )
        const resultSequence =
          res && typeof res === 'object' && typeof res.resultSequence === 'number'
            ? res.resultSequence
            : res && typeof res === 'object' && typeof res.sequence === 'number'
              ? res.sequence
              : undefined

        if (
          resultSequence !== undefined &&
          (!input.snapshot || input.snapshot.snapshotSequence < resultSequence)
        ) {
          this.updateEntry(entry.commandId, {
            status: 'acknowledged',
            resultSequence,
            dispatched: { session: activeSession, history: input.commandHistory },
          })
        } else {
          this.remove(entry.commandId)
        }
      } catch (err) {
        if (shouldRetryThreadOutboxDelivery(err)) {
          const delay = threadOutboxRetryDelayMs(attemptNum)
          this.updateEntry(entry.commandId, {
            status: 'queued',
            lastError: err instanceof Error ? err.message : String(err),
          })
          const existingTimer = this.retryTimers.get(entry.commandId)
          if (existingTimer !== undefined) clearTimeout(existingTimer)
          this.retryTimers.set(
            entry.commandId,
            setTimeout(() => {
              this.retryTimers.delete(entry.commandId)
              void this.flushEnvironment(input)
            }, delay),
          )
        } else {
          this.updateEntry(entry.commandId, {
            status: 'failed',
            lastError: err instanceof Error ? err.message : String(err),
          })
        }
      }
    }
  }

  private updateEntry(commandId: string, patch: Partial<ThreadOutboxEntry>): void {
    this.entries = this.entries.map((entry) =>
      entry.commandId === commandId ? { ...entry, ...patch } : entry,
    )
    this.notify()
  }

  dispose(): void {
    for (const timer of this.retryTimers.values()) clearTimeout(timer)
    this.retryTimers.clear()
    this.listeners.clear()
  }
}
