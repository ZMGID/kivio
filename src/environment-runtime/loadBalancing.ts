import type { HostResourcesSnapshot } from '../api/environmentContracts'

export interface LoadBalanceCandidate {
  readonly environmentId: string
  readonly resources: HostResourcesSnapshot | null
  /** Client receipt timestamp avoids comparing unsynchronized clocks across machines. */
  readonly receivedAt?: number
  readonly weight: number
  /** Descriptor's `alwaysOn`: `false` marks a laptop that may sleep mid-run. */
  readonly alwaysOn?: boolean | null
}

/**
 * Selects the optimal machine to host a new conversation draft across multiple environments:
 * 1. Filters out offline/unweighted machines (`weight <= 0`), stale resource samples (`> 15s` old),
 *    overloaded CPUs (`cpuUtilization >= 0.95`), and memory-starved hosts (`availableMemory <= 5%`).
 * 2. Tier priority: Always-on machines (`alwaysOn !== false`) strictly outrank portable laptops (`alwaysOn === false`).
 * 3. Within the same tier, maximizes:
 *      `Score = weight * cpuCount * (1 - cpuUtilization) * (availableMemoryBytes / totalMemoryBytes)`
 */
export function chooseLoadBalancedEnvironment(
  candidates: ReadonlyArray<LoadBalanceCandidate>,
  nowMs: number,
): string | null {
  let selected: string | null = null
  let bestScore = 0
  let selectedStaysOnline = false

  for (const { environmentId, resources, receivedAt, weight, alwaysOn } of candidates) {
    const sampledAt = receivedAt ?? resources?.sampledAt ?? 0
    if (
      !resources ||
      !Number.isFinite(weight) ||
      weight <= 0 ||
      nowMs - sampledAt > 15_000 ||
      sampledAt > nowMs + 5_000 ||
      resources.cpuUtilization === null ||
      resources.cpuUtilization >= 0.95 ||
      resources.totalMemoryBytes <= 0 ||
      resources.cpuCount <= 0
    ) {
      continue
    }

    const memoryAvailableRatio = resources.availableMemoryBytes / resources.totalMemoryBytes
    if (memoryAvailableRatio <= 0.05) continue

    const score =
      weight *
      resources.cpuCount *
      (1 - resources.cpuUtilization) *
      memoryAvailableRatio
    const staysOnline = alwaysOn !== false

    if (staysOnline === selectedStaysOnline ? score > bestScore : staysOnline) {
      selected = environmentId
      bestScore = score
      selectedStaysOnline = staysOnline
    }
  }

  return selected
}
