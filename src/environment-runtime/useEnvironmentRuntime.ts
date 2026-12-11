import { useEffect, useSyncExternalStore } from 'react'
import {
  getSharedEnvironmentRegistry,
  type EnvironmentRegistry,
  type EnvironmentRuntimeSnapshot,
} from './registry'

export function useEnvironmentRuntimeSnapshot(
  registry: EnvironmentRegistry = getSharedEnvironmentRegistry(),
): EnvironmentRuntimeSnapshot {
  useEffect(() => {
    void registry.start()
  }, [registry])
  return useSyncExternalStore(registry.subscribe, registry.getSnapshot, registry.getSnapshot)
}
