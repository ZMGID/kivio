const serverClockOffsets = new Map<string, number>()

/**
 * Records an RTT-calibrated clock offset for an environment.
 * The host stamped `serverTimeMs` between `requestedAtMs` and `receivedAtMs`,
 * so any value inside `[requestedAtMs, receivedAtMs]` reads as 0 offset rather
 * than shifting timers by network latency.
 */
export function recordServerClock(
  environmentId: string,
  sample: {
    readonly serverTimeMs: number | undefined
    readonly requestedAtMs: number
    readonly receivedAtMs: number
  },
): void {
  const { serverTimeMs, requestedAtMs, receivedAtMs } = sample
  if (serverTimeMs === undefined || !Number.isFinite(serverTimeMs)) {
    serverClockOffsets.delete(environmentId)
    return
  }
  const offset =
    serverTimeMs > receivedAtMs
      ? serverTimeMs - receivedAtMs
      : serverTimeMs < requestedAtMs
        ? serverTimeMs - requestedAtMs
        : 0
  serverClockOffsets.set(environmentId, offset)
}

/**
 * Updates a known offset using a live host-stamped event timestamp, which gives
 * a lower bound on the host clock (recovering when a VM/WSL clock catches up after sleep).
 */
export function observeServerTime(
  environmentId: string,
  serverTimeMs: number,
  receivedAtMs: number,
): void {
  const currentOffset = serverClockOffsets.get(environmentId)
  if (
    currentOffset === undefined ||
    !Number.isFinite(serverTimeMs) ||
    !Number.isFinite(receivedAtMs)
  ) {
    return
  }
  if (receivedAtMs + currentOffset >= serverTimeMs) return
  serverClockOffsets.set(environmentId, serverTimeMs - receivedAtMs)
}

export function getServerClockOffset(environmentId: string): number {
  return serverClockOffsets.get(environmentId) ?? 0
}

export function toServerClock(environmentId: string, clientMs: number): number {
  return clientMs + (serverClockOffsets.get(environmentId) ?? 0)
}

export function resetServerClocksForTest(): void {
  serverClockOffsets.clear()
}
