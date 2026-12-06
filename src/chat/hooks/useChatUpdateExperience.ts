import { useCallback, useEffect, useRef, useState } from 'react'
import { api, isTauriRuntime, type Settings } from '../../api/tauri'
import {
  getSettingsCached,
  markReleaseHighlightsSeenCached,
  subscribeSettings,
} from '../../api/settingsCache'
import { notifyError } from '../../components/appNoticeStore'
import type { Lang } from '../../components/i18n'
import type { SettingsTab } from '../../settings/public/tabs'
import { getSharedAppUpdateStore } from '../../settings/public/updates'
import { hashPath, setHash } from '../chatRoutes'
import { chatRouteKind } from '../routeCodec'
import {
  findPendingReleaseHighlight,
  findReleaseHighlightForVersion,
  PREVIEW_RELEASE_HIGHLIGHT,
  type ReleaseHighlightAction,
  type ReleaseHighlightEntry,
} from '../releaseHighlights/catalog'
import { useTauriEvent } from './useTauriEvent'

export function useChatUpdateExperience({
  chatView,
  onOpenSettingsTab,
  entries,
  allowDevPreview = import.meta.env.DEV,
}: {
  chatView: string
  onOpenSettingsTab: (tab: SettingsTab) => void
  entries?: readonly ReleaseHighlightEntry[]
  allowDevPreview?: boolean
}) {
  const updateStore = getSharedAppUpdateStore()
  const [appVersion, setAppVersion] = useState('')
  const [loadedSettings, setLoadedSettings] = useState<Settings | null>(null)
  const [modalState, setModalState] = useState<{
    entry: ReleaseHighlightEntry
    isPreview: boolean
  } | null>(null)

  const autoCheckRef = useRef<boolean>(true)
  const suppressedByOnboardingRef = useRef(chatView === 'onboarding')
  const promptedThisSessionRef = useRef(false)
  const appVersionRef = useRef('')

  if (chatView === 'onboarding') {
    suppressedByOnboardingRef.current = true
  }

  useEffect(() => {
    let cancelled = false
    void getSettingsCached()
      .then((settings) => {
        if (cancelled) return
        const autoCheck = settings.autoCheckUpdate !== false
        autoCheckRef.current = autoCheck
        if (settings.onboardingStatus === 'pending') {
          suppressedByOnboardingRef.current = true
        }
        setLoadedSettings(settings)
        if (isTauriRuntime()) {
          updateStore.notifyPageOpened(autoCheck)
        }
      })
      .catch(() => {})

    if (isTauriRuntime()) {
      void api
        .getAppVersion()
        .then((ver) => {
          if (cancelled) return
          appVersionRef.current = ver
          setAppVersion(ver)
        })
        .catch(() => {})
    }

    return () => {
      cancelled = true
    }
  }, [updateStore])

  useEffect(() => {
    return subscribeSettings((next) => {
      const autoCheck = next.autoCheckUpdate !== false
      autoCheckRef.current = autoCheck
      if (next.onboardingStatus === 'pending') {
        suppressedByOnboardingRef.current = true
      }
      setLoadedSettings(next)
      if (isTauriRuntime()) {
        updateStore.syncAutoCheck(autoCheck)
      }
    })
  }, [updateStore])

  useTauriEvent(
    api.onChatOpenRequest,
    () => {
      if (!isTauriRuntime()) return
      const kind = chatRouteKind(hashPath())
      if (kind === 'popout' || kind === 'other') return
      updateStore.notifyPageOpened(autoCheckRef.current)
    },
    [updateStore],
  )

  useEffect(() => {
    if (!loadedSettings || !appVersion) return
    if (chatView === 'onboarding' || suppressedByOnboardingRef.current || promptedThisSessionRef.current) {
      return
    }
    if (loadedSettings.onboardingStatus !== 'completed' && loadedSettings.onboardingStatus !== 'skipped') {
      return
    }
    const pending = findPendingReleaseHighlight(
      appVersion,
      loadedSettings.seenReleaseHighlights,
      entries,
    )
    if (!pending) return
    promptedThisSessionRef.current = true
    setModalState({ entry: pending, isPreview: false })
  }, [appVersion, chatView, entries, loadedSettings])

  const markOnboardingFinished = useCallback(() => {
    suppressedByOnboardingRef.current = true
    const ver = appVersionRef.current
    if (!ver) return
    const currentEntry = findReleaseHighlightForVersion(ver, entries)
    if (currentEntry) {
      void markReleaseHighlightsSeenCached([currentEntry.id]).catch((err) => {
        console.error('Failed to mark release highlight seen after onboarding:', err)
      })
    }
  }, [entries])

  const closeHighlightModal = useCallback(() => {
    setModalState((current) => {
      if (!current) return null
      if (!current.isPreview) {
        void markReleaseHighlightsSeenCached([current.entry.id]).catch((err) => {
          console.error('Failed to persist seen release highlight:', err)
        })
      }
      return null
    })
  }, [])

  const handleHighlightAction = useCallback(
    (action: ReleaseHighlightAction) => {
      if (action.kind === 'settings') {
        onOpenSettingsTab(action.tab)
      } else if (action.kind === 'route') {
        setHash(action.hash)
      } else if (action.kind === 'external') {
        void api.openExternal(action.url).catch((error) => {
          notifyError(error instanceof Error ? error.message : String(error))
        })
      }
    },
    [onOpenSettingsTab],
  )

  const resolveReleaseHighlightsLabel = useCallback(
    (version: string, lang: Lang): string | undefined => {
      const targetVersion = version || appVersionRef.current
      if (targetVersion && findReleaseHighlightForVersion(targetVersion, entries)) {
        return lang === 'zh' ? '查看本版新特性' : "What's new"
      }
      if (allowDevPreview) {
        return lang === 'zh' ? '预览重大更新弹窗' : 'Preview Update Spotlight'
      }
      return undefined
    },
    [allowDevPreview, entries],
  )

  const openReleaseHighlightsFromAbout = useCallback(
    (version: string) => {
      const targetVersion = version || appVersionRef.current
      const matched = targetVersion ? findReleaseHighlightForVersion(targetVersion, entries) : null
      if (matched) {
        setModalState({ entry: matched, isPreview: true })
        return
      }
      if (allowDevPreview) {
        setModalState({ entry: PREVIEW_RELEASE_HIGHLIGHT, isPreview: true })
      }
    },
    [allowDevPreview, entries],
  )

  return {
    activeHighlight: modalState?.entry ?? null,
    closeHighlightModal,
    handleHighlightAction,
    markOnboardingFinished,
    resolveReleaseHighlightsLabel,
    openReleaseHighlightsFromAbout,
  }
}
