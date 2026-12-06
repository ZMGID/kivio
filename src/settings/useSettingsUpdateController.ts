import { useEffect, useMemo, useSyncExternalStore } from 'react'
import { api } from '../api/tauri'
import {
  createAppUpdateStore,
  getSharedAppUpdateStore,
  type SettingsUpdatePort,
} from './appUpdateStore'

export type { SettingsUpdatePort } from './appUpdateStore'

export function useSettingsUpdateController(
  autoCheckUpdate: boolean | null | undefined,
  port: SettingsUpdatePort = api,
) {
  const store = useMemo(
    () => (port === api ? getSharedAppUpdateStore() : createAppUpdateStore(port)),
    [port],
  )

  useEffect(() => {
    if (port === api) return
    return () => {
      store.dispose()
    }
  }, [port, store])

  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot)

  useEffect(() => {
    store.syncAutoCheck(autoCheckUpdate)
  }, [autoCheckUpdate, store])

  return {
    status: snapshot.status,
    info: snapshot.info,
    downloadState: snapshot.downloadState,
    downloadPercent: snapshot.downloadPercent,
    downloadError: snapshot.downloadError,
    check: store.check,
    downloadAndInstall: store.downloadAndInstall,
    install: store.install,
    openReleasePage: store.openReleasePage,
    openGithubReleases: store.openGithubReleases,
    dismiss: store.dismiss,
  }
}
