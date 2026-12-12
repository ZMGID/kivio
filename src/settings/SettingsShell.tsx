import { SidebarNavItem } from '../components/SidebarNavItem'
import { ErrorNotice } from '../components/AppNotice'
import { useModelDatabase } from '../data/useModelDatabase'
import { forwardRef, useImperativeHandle, useState, useEffect, useCallback, useMemo, useRef, useSyncExternalStore, type ReactNode, type SetStateAction } from 'react'
import {
  X, RefreshCw,
  ArrowLeft, Palette, CloudUpload, MessageSquareMore, Globe,
} from 'lucide-react'
import { confirm, open, save } from '@tauri-apps/plugin-dialog'
import {
  api,
  type Settings as SettingsType,
  type ModelProvider,
  type ModelInfo,
  type DefaultPromptTemplates,
  type ChatToolsConfig,
  type ChatNativeToolsConfig,
  type ChatMemoryConfig,
} from '../api/tauri'
import {
  getSettingsSnapshotCached,
  importSettingsSnapshotCached,
  peekSettingsSnapshot,
  refreshSettingsSnapshot,
  saveSettingsSnapshotCached,
  subscribeSettingsSnapshot,
  updateSettingsCached,
} from '../api/settingsCache'
import { SettingsEditorController, type SettingsCloseOptions } from './SettingsEditorController'
import { useSettingsUpdateController } from './useSettingsUpdateController'
import { useSettingsOcrDownloads } from './useSettingsOcrDownloads'
import { useSettingsPermissions } from './useSettingsPermissions'
import { applyProviderDraftIntent, type ProviderDraftIntent } from './providerDraftIntents'
import { i18n, LangContext, type Lang } from '../components/i18n'
import {
  GeneralIcon, HotkeysIcon, TranslateIcon, LensIcon, ChatIcon, MemoryIcon, MixerIcon,
  CliIcon, ComputerIcon, WebSearchIcon, SessionsIcon, UsageIcon, ProvidersIcon, AboutIcon, HooksIcon, PluginIcon,
} from './NavIcons'
import { formatHotkeyError, getPlatform } from './utils'
import { type ProviderPreset } from './providerPresets'
import { ProviderModelsPicker } from './ProviderModelsPicker'
import { ScreenshotTranslationSettings } from './ScreenshotTranslationSettings'
import { UsageStatsPanel } from './UsageStatsPanel'
import { UsageLimitsPanel } from './UsageLimitsPanel'
import { RequestDebugPanel } from './RequestDebugPanel'
import { ExternalAgentsSettings } from './ExternalAgentsSettings'
import { HotkeysTab } from './tabs/HotkeysTab'
import { LensTab } from './tabs/LensTab'
import { MixerTab } from './tabs/MixerTab'
import { TranslateTab } from './tabs/TranslateTab'
import { MemoryTab } from './tabs/MemoryTab'
import { ChatTab } from './tabs/ChatTab'
import { ProvidersTab } from './tabs/ProvidersTab'
import { HooksTab } from './tabs/HooksTab'
import { ComputerControlTab } from './tabs/ComputerControlTab'
import { AppearanceGroup, BehaviorGroup, PermissionsGroup, NetworkProxyGroup } from './tabs/GeneralTab'
import type { CustomProxyDraft } from './tabs/GeneralTab'
import { AppInfoGroup, UpdateGroup } from './tabs/AboutTab'
import { useSettingsMemoryEditor } from './useSettingsMemoryEditor'
import { useProviderCatalogController } from './useProviderCatalogController'
import { useSettingsBackupController } from './useSettingsBackupController'
import { BackupSection } from './BackupSection'
import { useSettingsHotkeyRecorder, type HotkeyScopeKey } from './useSettingsHotkeyRecorder'
import { useProviderModalController } from './useProviderModalController'
import { useSettingsOnboardingController } from './useSettingsOnboardingController'
import { ModelDetailDrawer } from './ModelDetailDrawer'
import { ProviderModelTestModal } from './ProviderModelTestModal'
import { Button } from '../components/Button'
import { confirmDialog } from '../components/dialogQueue'
import { ThemeTab } from './tabs/ThemeTab'
import type { ThemeDefinition } from '../theme/types'
import { resolveModelInfo } from '../data/modelMatching'
import { loadLastModel, resolvePreferredChatModel } from '../data/chatModelPreference'
import { useWindowInteractionFocus } from '../api/windowFocus'
import { UI_FONT_PX_MIN, UI_FONT_PX_MAX } from './uiFont'
import {
  SettingRow,
  SettingsGroup,
} from './components'
import { WebSearchPanel } from './WebSearchPanel'
import { ImChannelsTab } from './im/ImChannelsTab'
import { RemoteAccessTab } from './remote/RemoteAccessTab'
import { KivioLinkEnvironmentsSection } from './remote/KivioLinkEnvironmentsSection'

import type { SettingsTab } from './public/tabs'

type SettingsData = SettingsType
// UI 字号：以 px 展示、以整体缩放（zoom）实现。CSS 全是 px 硬编码，做不了真正的 rem 基准字号，
// 故 14px 锚定为 100%，输入 px → scale = px/14。ponytail: zoom 代理，若将来全量 rem 化可换真基准。
const UI_FONT_BASE_PX = 14

export interface SettingsShellProps {
  variant: 'standalone' | 'embedded'
  onClose: () => void
  onSettingsChange: () => void
  onReady?: () => void
  reserveTrafficLightSpace?: boolean
  /** 打开设置面板时选中的侧栏项（如 Chat 内嵌设置默认 AI 客户端） */
  initialTab?: SettingsTab
  onTabChange?: (tab: SettingsTab) => void
  /** embedded 单页模式：隐藏左侧设置导航，只显示 initialTab 对应页（如从扩展点「知识库」进入） */
  hideNav?: boolean
  /** embedded 左栏底部槽位（聊天窗口放账号行，与聊天侧栏一致）。 */
  navFooter?: ReactNode
  /** Chat 宿主提供的领域视图；设置只决定它们出现的位置。 */
  renderSessionCenter?: (lang: Lang) => ReactNode
  renderPluginCenter?: (lang: Lang) => ReactNode
  renderReleaseNotes: (markdown: string) => ReactNode
  onOpenReleaseHighlights?: (appVersion: string) => void
  resolveReleaseHighlightsLabel?: (appVersion: string, lang: Lang) => string | undefined
}

export interface SettingsShellHandle {
  requestClose: (options?: SettingsCloseOptions) => void
}

/** 快捷键作用域。原本是组件体内的局部 type，抽 HotkeysTab 后需要跨模块共享，提到模块作用域。 */
export type { HotkeyScopeKey } from './useSettingsHotkeyRecorder'

function resolveEffectiveChatModel(settings: SettingsData): { provider?: ModelProvider, model: string } {
  const selected = resolvePreferredChatModel({
    providers: settings.providers,
    last: loadLastModel(),
    storedChat: settings.defaultModels.chat,
    legacyChat: { providerId: settings.chatProviderId, model: settings.chatModel },
    lens: { providerId: settings.lens?.providerId || '', model: settings.lens?.model || '' },
    translator: { providerId: settings.translatorProviderId, model: settings.translatorModel },
  })

  return {
    provider: settings.providers.find((provider) => provider.id === selected.providerId),
    model: selected.model || '',
  }
}

function resolveEffectiveChatMaxOutput(settings: SettingsData, fallbackTokens: number) {
  const { provider, model } = resolveEffectiveChatModel(settings)
  const override = model ? provider?.modelOverrides?.[model]?.maxOutput : undefined
  const modelInfo = model ? resolveModelInfo(model, provider?.modelOverrides, provider) : {}
  const maxOutput = override || modelInfo.maxOutput || fallbackTokens
  const source: 'override' | 'database' | 'fallback' = override
    ? 'override'
    : modelInfo.maxOutput
      ? 'database'
      : 'fallback'

  return { maxOutput, source, model, provider }
}

/**
 * 设置面板主组件（standalone / embedded 双宿主）
 */
export const SettingsShell = forwardRef<SettingsShellHandle, SettingsShellProps>(function SettingsShell(
  { variant, onClose, onSettingsChange, onReady, reserveTrafficLightSpace = false, initialTab, onTabChange, hideNav = false, navFooter, renderSessionCenter, renderPluginCenter, renderReleaseNotes, onOpenReleaseHighlights, resolveReleaseHighlightsLabel },
  ref,
) {
  const onSettingsChangeRef = useRef(onSettingsChange)
  onSettingsChangeRef.current = onSettingsChange
  const editorControllerRef = useRef<SettingsEditorController | null>(null)
  if (!editorControllerRef.current) {
    editorControllerRef.current = new SettingsEditorController({
      peek: peekSettingsSnapshot,
      load: getSettingsSnapshotCached,
      refresh: refreshSettingsSnapshot,
      save: saveSettingsSnapshotCached,
      subscribe: subscribeSettingsSnapshot,
      import: importSettingsSnapshotCached,
    }, () => onSettingsChangeRef.current())
  }
  const editorController = editorControllerRef.current
  const editorView = useSyncExternalStore(editorController.subscribe, () => editorController.snapshot)
  const { settings, loading, loadError, hasUnsavedChanges } = editorView
  const setSettings = useCallback((update: SetStateAction<SettingsData | null>) => {
    editorController.edit((current) => {
      const next = typeof update === 'function' ? update(current) : update
      return next ?? current
    })
  }, [editorController])
  const [appVersion, setAppVersion] = useState('')
  const [localTab, setLocalTab] = useState<SettingsTab>(initialTab ?? 'general')
  const activeTab = onTabChange ? initialTab ?? 'general' : localTab
  const selectTab = onTabChange ?? setLocalTab

  const [themeDraft, setThemeDraft] = useState<ThemeDefinition | null>(null)
  const [customProxyDraft, setCustomProxyDraft] = useState<CustomProxyDraft | null>(null)
  const [usageView, setUsageView] = useState<'app' | 'limits' | 'calls' | 'debug'>('app')
  const [usageHeaderActionsHost, setUsageHeaderActionsHost] = useState<HTMLDivElement | null>(null)
  useEffect(() => {
    if (initialTab && !onTabChange) setLocalTab(initialTab)
  }, [initialTab, onTabChange])
  // 热键被占用未能注册的警告（保存已成功，只是提醒，不阻断）。
  const [saveWarning, setSaveWarning] = useState('')
  const hotkeyRecorder = useSettingsHotkeyRecorder((update) => editorController.edit(update))
  const recordingTarget = hotkeyRecorder.target
  const [defaultPrompts, setDefaultPrompts] = useState<DefaultPromptTemplates | null>(null)
  const [uiFontPxInput, setUiFontPxInput] = useState('')
  const [systemFonts, setSystemFonts] = useState<string[]>([])
  const permissions = useSettingsPermissions()
  const providerModals = useProviderModalController(settings?.providers.map((provider) => provider.id) ?? [])
  const selectedProviderId = providerModals.selectedId
  const modelPickerProviderId = providerModals.pickerId
  const confirmDeleteProviderId = providerModals.deleteId
  const drawerModel = providerModals.drawerModel
  const modelTestProviderId = providerModals.testId
  const { closePicker, cancelDelete } = providerModals
  const requestWindowFocus = useWindowInteractionFocus()
  useModelDatabase()
  const updates = useSettingsUpdateController(settings ? settings.autoCheckUpdate : null)
  const platform = getPlatform()
  const isMac = platform === 'macos'
  const hasSystemOcr = isMac || platform === 'windows'
  const ocrDownloads = useSettingsOcrDownloads(
    hasSystemOcr,
    settings?.screenshotTranslation?.rapidOcrTier ?? 'standard',
  )
  // 加载失败时的错误信息；非空则渲染错误 UI 而不是用合成默认值进入正常视图
  // （否则用户可能没察觉就自动保存把磁盘真实数据覆盖掉）
  const [reloadKey, setReloadKey] = useState(0)
  const readyEmittedRef = useRef(false)
  const toastClearTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const embeddedNavListRef = useRef<HTMLElement | null>(null)

  useEffect(() => {
    if (variant !== 'embedded') return
    const nav = embeddedNavListRef.current
    if (!nav || window.innerWidth > 767) return
    const activeItem = nav.querySelector<HTMLElement>('[aria-current="page"]')
    activeItem?.scrollIntoView({ inline: 'center', block: 'nearest', behavior: 'smooth' })
  }, [activeTab, variant])

  const lang = settings?.settingsLanguage || 'zh'
  const memoryEditor = useSettingsMemoryEditor(undefined, lang, activeTab === 'memory')
  const providerCatalog = useProviderCatalogController({
    fetch: api.fetchModelCatalog,
    getProvider: (id) => editorController.snapshot.settings?.providers.find((provider) => provider.id === id),
    apply: (id, updates) => editorController.edit((current) => applyProviderDraftIntent(current, { type: 'update', id, updates })),
  })
  const settingsBackup = useSettingsBackupController({
    chatBackup: {
      pickExport: () => save({ defaultPath: 'kivio-chat-backup.zip', filters: [{ name: 'Kivio chat backup', extensions: ['zip'] }] }),
      pickImport: async () => {
        const path = await open({ multiple: false, filters: [{ name: 'Kivio chat backup', extensions: ['zip'] }] })
        return typeof path === 'string' ? path : null
      },
      export: api.exportChatBackup,
      restore: api.restoreChatBackup,
      confirmRestore: () => confirm(lang === 'zh'
        ? '将替换项目记录、助手、集和全部聊天数据。备份涵盖的笔记、记忆、知识库和数字员工数据（含家目录文件）也会被替换。恢复后应用会重启，原数据保留在本机。继续？'
        : 'Replace project records, assistants, sets and all chat data? The restore also replaces notes, memory, knowledge bases and Bot data (including home files) when covered by the archive. The app restarts after restore and retains your previous data locally.',
      { title: lang === 'zh' ? '恢复聊天全量备份' : 'Restore full chat backup', kind: 'warning' }),
    },
    webdav: {
      load: api.webdavLoad,
      save: api.webdavSave,
      test: api.webdavTest,
      list: api.webdavList,
      upload: async (kind) => {
        if (kind === 'configuration' && !await editorController.flush()) throw new Error(lang === 'zh' ? '设置尚未保存，请先解决保存错误。' : 'Save your settings before exporting.')
        return api.webdavUpload(kind)
      },
      download: api.webdavDownload,
      release: api.webdavRelease,
      delete: api.webdavDelete,
      confirmRestore: () => confirm(lang === 'zh' ? '将覆盖当前设置，并导入备份中的助手和集。继续？' : 'This replaces current settings and imports assistants and sets. Continue?',
        { title: lang === 'zh' ? '恢复远程配置' : 'Restore remote configuration', kind: 'warning' }),
      confirmDelete: (name) => confirm(lang === 'zh' ? `删除远程备份 ${name}？此操作无法撤销。` : `Delete remote backup ${name}? This cannot be undone.`,
        { title: lang === 'zh' ? '删除备份' : 'Delete backup', kind: 'warning' }),
    },
    pickImport: async () => {
      const selected = await open({ multiple: false, filters: [{ name: 'Kivio backup', extensions: ['zip', 'json'] }] })
      return typeof selected === 'string' ? selected : null
    },
    pickExport: () => save({
      defaultPath: 'kivio-configuration.zip',
      filters: [{ name: 'Kivio configuration', extensions: ['zip'] }],
    }),
    import: (path, trusted) => editorController.import(path, trusted),
    export: async (path) => {
      if (!await editorController.flush()) throw new Error(lang === 'zh' ? '设置尚未保存，请先解决保存错误。' : 'Save your settings before exporting.')
      await api.exportSettings(path)
    },
  }, lang)
  const onboarding = useSettingsOnboardingController({
    flush: () => editorController.flush(),
    writePending: () => updateSettingsCached((current) => ({ ...current, onboardingStatus: 'pending' })),
    committed: () => onSettingsChangeRef.current(),
    navigate: () => { window.location.hash = '#chat/onboarding' },
  }, lang)
  const t = i18n[lang]
  const controllerSaveError = editorView.saveError.startsWith('Settings conflict: ')
    ? `${lang === 'zh' ? '设置冲突：' : 'Settings conflict: '}${editorView.saveError.slice('Settings conflict: '.length)}`
    : editorView.saveError.startsWith('Save failed: ')
      ? `${lang === 'zh' ? '保存失败：' : 'Save failed: '}${formatHotkeyError(editorView.saveError.slice('Save failed: '.length), lang)}`
      : editorView.saveError
  const visibleSaveError = providerCatalog.error
    ? `${lang === 'zh' ? '获取模型失败：' : 'Could not fetch models: '}${providerCatalog.error}`
    : controllerSaveError

  // 客户端热键冲突检测:在保存前发现"两个启用功能用了同一个组合"。
  // OS 层面的冲突(Spotlight 占用 Cmd+Space 等)仍需保存后从后端拿到结果。
  // 返回每个 scope 对应的"和谁冲突"——前端各 HotkeyInput 拿到对应 scope 的伙伴名后,
  // 用 hotkeyScope* 模板自己拼本地化字符串。
  const hotkeyConflicts = useMemo<Partial<Record<HotkeyScopeKey, HotkeyScopeKey>>>(() => {
    if (!settings) return {}
    const slots: Array<{ scope: HotkeyScopeKey; hotkey: string; enabled: boolean }> = [
      { scope: 'main', hotkey: settings.hotkey || '', enabled: !!(settings.hotkey || '').trim() },
      { scope: 'chat', hotkey: settings.chatHotkey || '', enabled: !!(settings.chatHotkey || '').trim() },
      {
        scope: 'closeChat',
        hotkey: settings.closeChatHotkey || '',
        enabled: !!(settings.closeChatHotkey || '').trim(),
      },
      {
        scope: 'screenshotTranslation',
        hotkey: settings.screenshotTranslation.hotkey,
        enabled: settings.screenshotTranslation.enabled,
      },
      {
        scope: 'screenshotTranslationText',
        hotkey: settings.screenshotTranslation.textHotkey,
        enabled: settings.screenshotTranslation.enabled,
      },
      {
        scope: 'screenshotTranslationReplace',
        hotkey: settings.screenshotTranslation.replaceHotkey || '',
        enabled: settings.screenshotTranslation.enabled
          && settings.screenshotTranslation.replaceEnabled !== false,
      },
      { scope: 'screenshotAnnotate', hotkey: settings.screenshotAnnotate.hotkey, enabled: settings.screenshotAnnotate.enabled },
      { scope: 'lens', hotkey: settings.lens.hotkey, enabled: settings.lens.enabled },
    ]
    const groups = new Map<string, HotkeyScopeKey[]>()
    for (const s of slots) {
      const key = s.hotkey.trim().toLowerCase()
      if (!key || !s.enabled) continue
      const list = groups.get(key) ?? []
      list.push(s.scope)
      groups.set(key, list)
    }
    const out: Partial<Record<HotkeyScopeKey, HotkeyScopeKey>> = {}
    for (const list of groups.values()) {
      if (list.length < 2) continue
      for (const scope of list) {
        const partner = list.find(other => other !== scope)
        if (partner) out[scope] = partner
      }
    }
    return out
  }, [settings])

  const SCOPE_I18N_KEY: Record<HotkeyScopeKey, 'hotkeyScopeTranslator' | 'hotkeyScopeChat' | 'hotkeyScopeCloseChat' | 'hotkeyScopeScreenshot' | 'hotkeyScopeScreenshotText' | 'hotkeyScopeScreenshotReplace' | 'annotateHotkeyLabel' | 'hotkeyScopeLens'> = {
    main: 'hotkeyScopeTranslator',
    chat: 'hotkeyScopeChat',
    closeChat: 'hotkeyScopeCloseChat',
    screenshotTranslation: 'hotkeyScopeScreenshot',
    screenshotTranslationText: 'hotkeyScopeScreenshotText',
    screenshotTranslationReplace: 'hotkeyScopeScreenshotReplace',
    screenshotAnnotate: 'annotateHotkeyLabel',
    lens: 'hotkeyScopeLens',
  }
  const conflictMessageFor = (scope: HotkeyScopeKey): string | undefined => {
    const partner = hotkeyConflicts[scope]
    if (!partner) return undefined
    return t.hotkeyConflictWith.replace('{partner}', t[SCOPE_I18N_KEY[partner]])
  }

  // 初始化：加载设置、版本号、默认提示词
  // 重试通过递增 reloadKey 触发本 effect 重跑
  useEffect(() => {
    let active = true
    readyEmittedRef.current = false
    editorController.start()
    api.getAppVersion()
      .then((ver: string) => {
        if (active) setAppVersion(ver)
      })
      .catch(() => {
        if (active) setAppVersion('unknown')
      })
    api.getDefaultPromptTemplates()
      .then((templates) => {
        if (active) setDefaultPrompts(templates)
      })
      .catch((err) => {
        console.error('Failed to load default prompt templates:', err)
      })
    // resizeWindow 已在 App.tsx 中处理，此处不再重复调用
    return () => {
      active = false
    }
  }, [editorController, reloadKey])

  useEffect(() => () => editorController.dispose(), [editorController])

  // 首屏内容就绪信号：settings 数据就绪或错误态就绪时触发一次。用于让宿主（Chat→App）
  // 把窗口 show 推迟到设置页可渲染之后，避免“窗口已弹出但在转圈”。传了 onReady 就触发，
  // 不再限定 standalone（旧独立设置窗时代的遗留条件）。
  useEffect(() => {
    if (!onReady) return
    if (!loading && !readyEmittedRef.current && (settings || loadError)) {
      readyEmittedRef.current = true
      onReady()
    }
  }, [loadError, loading, onReady, settings])

  const uiFontScale = settings?.uiFontScale
  useEffect(() => {
    if (uiFontScale === undefined) return
    setUiFontPxInput(String(Math.round((uiFontScale ?? 1) * UI_FONT_BASE_PX)))
  }, [uiFontScale])

  const commitUiFontPx = (raw: string, commit: boolean) => {
    if (!settings) return
    const fallback = String(Math.round((settings.uiFontScale ?? 1) * UI_FONT_BASE_PX))
    if (raw.trim() === '') {
      if (commit) setUiFontPxInput(fallback)
      return
    }
    const parsed = Number.parseInt(raw, 10)
    if (Number.isNaN(parsed)) {
      if (commit) setUiFontPxInput(fallback)
      return
    }
    const clamped = Math.min(UI_FONT_PX_MAX, Math.max(UI_FONT_PX_MIN, parsed))
    if (commit) setUiFontPxInput(String(clamped))
    updateSettings({ uiFontScale: clamped / UI_FONT_BASE_PX })
  }

  // 系统已装字体列表，仅拉取一次（前端无法枚举，走后端 CoreText/GDI）。
  useEffect(() => {
    let alive = true
    api.listSystemFonts().then((fonts) => {
      if (alive) setSystemFonts(fonts)
    })
    return () => {
      alive = false
    }
  }, [])

  /**
   * 立即把当前草稿写盘。自动保存与关闭前 flush 共用。
   * 保存中若草稿又变了，收尾后会再跑一轮，避免丢字。
   */
  const persistSettingsNow = useCallback(() => editorController.flush(), [editorController])

  useEffect(() => {
    return () => {
      if (toastClearTimerRef.current) clearTimeout(toastClearTimerRef.current)
    }
  }, [])

  // 错误 / 热键警告：短暂 toast，几秒后自动消失
  useEffect(() => {
    if (!saveWarning) return
    if (toastClearTimerRef.current) clearTimeout(toastClearTimerRef.current)
    toastClearTimerRef.current = setTimeout(() => {
      setSaveWarning('')
      toastClearTimerRef.current = null
    }, 5000)
    return () => {
      if (toastClearTimerRef.current) {
        clearTimeout(toastClearTimerRef.current)
        toastClearTimerRef.current = null
      }
    }
  }, [saveWarning])

  /**
   * 关闭设置页：默认等待 flush 成功；显式 waitForSave=false 才立即退场。
   */
  const handleCloseRequest = useCallback((options?: SettingsCloseOptions) => {
    if (recordingTarget) return
    void (async () => {
      if (themeDraft && !await confirmDialog({
        message: lang === 'zh' ? '自定义主题尚未保存。放弃编辑并关闭？' : 'The custom theme is not saved. Discard edits and close?',
        danger: true,
      })) return
      setThemeDraft(null)
      await editorController.requestClose(onClose, options)
    })()
  }, [editorController, onClose, recordingTarget, themeDraft, lang])

  useImperativeHandle(ref, () => ({ requestClose: handleCloseRequest }), [handleCloseRequest])

  const handleSettingsDragMouseDown = useCallback((event: React.MouseEvent<HTMLElement>) => {
    if (event.button !== 0) return
    const target = event.target as HTMLElement | null
    if (target?.closest('button, input, textarea, select, [data-tauri-drag-region="false"]')) return
    event.preventDefault()
    void api.startDragging().catch((err) => {
      console.error('[settings-drag] startDragging failed:', err)
    })
  }, [])

  // 全局键盘：Esc 关闭、Cmd/Ctrl+S 立即 flush；弹窗打开时优先处理弹窗内的 Esc
  useEffect(() => {
    const handler = (e: KeyboardEvent) => {
      if (recordingTarget) return
      // 应用内确认框（原生 <dialog>）和自带 Esc 处理的弹窗/下拉菜单自己处理 Esc；
      // 捕获阶段在这里先接住会把整个设置页关掉（即便焦点落在弹窗外或 body 上）。
      if (
        (e.target instanceof Element && e.target.closest('dialog[open], [data-own-escape]')) ||
        (e.key === 'Escape' && document.querySelector('dialog[open], [data-own-escape]'))
      ) return

      if (modelPickerProviderId) {
        if (e.key === 'Escape') {
          e.preventDefault()
          e.stopPropagation()
          closePicker()
        }
        return
      }

      // 删除供应商弹窗：Esc 取消；不绑定 Enter，避免误触发破坏性删除
      if (confirmDeleteProviderId) {
        if (e.key === 'Escape') {
          e.preventDefault()
          e.stopPropagation()
          cancelDelete()
        }
        return
      }

      if (e.key === 'Escape') {
        handleCloseRequest()
      } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 's') {
        e.preventDefault()
        if (hasUnsavedChanges) void persistSettingsNow()
      }
    }
    window.addEventListener('keydown', handler, true)
    return () => window.removeEventListener('keydown', handler, true)
  }, [
    handleCloseRequest,
    recordingTarget,
    confirmDeleteProviderId,
    modelPickerProviderId,
    closePicker,
    cancelDelete,
    hasUnsavedChanges,
    persistSettingsNow,
  ])

  /**
   * 更新设置字段
   */
  const updateSettings = useCallback((updates: Partial<SettingsData>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, ...updates }
    })
  }, [setSettings])

  const commitThemeSettings = useCallback(async (update: (current: SettingsData) => SettingsData) => {
    const before = editorController.snapshot.settings
    if (!before) throw new Error('Settings are not loaded')
    const submitted = update(before)
    editorController.edit(submitted)
    if (!await editorController.flush()) {
      const message = editorController.snapshot.saveError || 'Theme settings could not be saved'
      // Keep the theme editor draft for retry, but never advertise an unconfirmed
      // selection as active. Do not roll back edits made while the save was pending.
      editorController.edit(current => {
        let restored = current
        for (const field of ['theme', 'themeColor', 'customThemes', 'translucentSidebar'] as const) {
          if (JSON.stringify(current[field]) === JSON.stringify(submitted[field])) {
            restored = { ...restored, [field]: before[field] }
          }
        }
        return restored
      })
      throw new Error(message)
    }
  }, [editorController])

  const [gzipInfoOpen, setGzipInfoOpen] = useState<Set<string>>(new Set())

  const updateDefaultModel = useCallback((
    key: keyof SettingsData['defaultModels'],
    providerId: string,
    model: string,
  ) => {
    setSettings((prev) => {
      if (!prev) return prev
      const defaultModels = {
        ...prev.defaultModels,
        [key]: { providerId, model },
      }
      return {
        ...prev,
        defaultModels,
        ...(key === 'chat' ? { chatProviderId: providerId, chatModel: model } : {}),
      }
    })
  }, [setSettings])

  const updateChatTools = useCallback((updates: Partial<ChatToolsConfig> | ((current: ChatToolsConfig) => Partial<ChatToolsConfig>)) => {
    setSettings((prev) => {
      if (!prev) return prev
      const patch = typeof updates === 'function' ? updates(prev.chatTools) : updates
      return { ...prev, chatTools: { ...prev.chatTools, ...patch } }
    })
  }, [setSettings])

  const updateNativeTools = useCallback((updates: Partial<ChatNativeToolsConfig>) => {
    setSettings((prev) => {
      if (!prev) return prev
      const chatTools = prev.chatTools
      return {
        ...prev,
        chatTools: {
          ...chatTools,
          nativeTools: {
            ...chatTools.nativeTools,
            ...updates,
          },
        },
      }
    })
  }, [setSettings])

  // 保存后若有热键被系统/其他应用占用未注册，后端推 hotkey-warning——提示但不视为保存失败。
  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | null = null
    void api.onHotkeyWarning((raw) => {
      if (cancelled) return
      const detail = formatHotkeyError(raw, lang).replace(/\n/g, ' / ')
      setSaveWarning(lang === 'zh' ? `已保存,但部分热键未注册:${detail}` : `Saved, but some hotkeys were not registered: ${detail}`)
    }).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    })
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [lang])

  const dispatchProviderIntent = useCallback((intent: ProviderDraftIntent) => {
    setSettings((current) => current ? applyProviderDraftIntent(current, intent) : current)
  }, [setSettings])

  const updateProvider = useCallback((id: string, updates: Partial<ModelProvider>) => {
    dispatchProviderIntent({ type: 'update', id, updates })
  }, [dispatchProviderIntent])

  const setProviderIcon = useCallback((id: string, iconKey: string) => {
    dispatchProviderIntent({ type: 'icon', id, iconKey })
  }, [dispatchProviderIntent])

  const reorderProviders = useCallback((fromId: string, toId: string) => {
    dispatchProviderIntent({ type: 'reorder', fromId, toId })
  }, [dispatchProviderIntent])

  /**
   * 添加新提供商
   */
  const addProvider = () => {
    if (!settings) return
    const newId = `provider-${Date.now()}`
    dispatchProviderIntent({ type: 'add', id: newId })
    providerModals.select(newId)
  }

  /** 用预设一键添加 provider —— baseUrl 和默认模型已填好，用户只需填 API key */
  const addProviderFromPreset = (preset: ProviderPreset) => {
    if (!settings) return
    const newId = `provider-${Date.now()}`
    dispatchProviderIntent({ type: 'add', id: newId, preset })
    providerModals.select(newId)
  }

  const deleteProvider = (id: string) => {
    if (!settings) return
    providerModals.providerDeleted(id)
    dispatchProviderIntent({ type: 'delete', id })
  }

  /**
   * 添加已启用模型
   */
  const addEnabledModel = (providerId: string, model: string) => {
    dispatchProviderIntent({ type: 'add-model', id: providerId, model })
  }

  const addAllEnabledModels = (providerId: string, models: string[]) => {
    dispatchProviderIntent({ type: 'add-models', id: providerId, models })
  }

  /**
   * 移除已启用模型
   * 移除后会自动更新使用该模型的功能到新的默认模型
   */
  const removeEnabledModel = (providerId: string, model: string) => {
    dispatchProviderIntent({ type: 'remove-model', id: providerId, model })
  }

  /**
   * 保存模型自定义参数
   */
  const saveModelOverride = useCallback((providerId: string, modelName: string, info: ModelInfo) => {
    dispatchProviderIntent({ type: 'save-override', id: providerId, model: modelName, info })
  }, [dispatchProviderIntent])

  /**
   * 重置模型参数为数据库默认值
   */
  const resetModelOverride = useCallback((providerId: string, modelName: string) => {
    dispatchProviderIntent({ type: 'reset-override', id: providerId, model: modelName })
  }, [dispatchProviderIntent])

  const openModelPicker = (providerId: string) => {
    providerModals.openPicker(providerId)
  }

  /**
   * 更新截图翻译配置
   */
  const updateScreenshotTranslation = useCallback((updates: Partial<SettingsData['screenshotTranslation']>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, screenshotTranslation: { ...prev.screenshotTranslation, ...updates } }
    })
  }, [setSettings])

  /**
   * 更新截图标注配置
   */
  const updateScreenshotAnnotate = useCallback((updates: Partial<NonNullable<SettingsData['screenshotAnnotate']>>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, screenshotAnnotate: { ...prev.screenshotAnnotate, ...updates } }
    })
  }, [setSettings])

  /**
   * 更新 Lens 配置
   */
  const updateLens = useCallback((updates: Partial<SettingsData['lens']>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, lens: { ...prev.lens, ...updates } }
    })
  }, [setSettings])

  const updateChat = useCallback((
    updates: Partial<NonNullable<SettingsData['chat']>>
      | ((current: NonNullable<SettingsData['chat']>) => Partial<NonNullable<SettingsData['chat']>>),
  ) => {
    setSettings((prev) => {
      if (!prev) return prev
      const current = prev.chat ?? ({} as NonNullable<SettingsData['chat']>)
      const patch = typeof updates === 'function' ? updates(current) : updates
      return { ...prev, chat: { ...prev.chat, ...patch } }
    })
  }, [setSettings])

  const updateVoice = useCallback((updates: Partial<NonNullable<SettingsData['voice']>>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, voice: { ...prev.voice, ...updates } }
    })
  }, [setSettings])

  const updateChatMemory = useCallback((updates: Partial<ChatMemoryConfig>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return { ...prev, chatMemory: { ...prev.chatMemory, ...updates } }
    })
  }, [setSettings])

  const updateLensWebSearch = useCallback((updates: Partial<NonNullable<SettingsData['lens']['webSearch']>>) => {
    setSettings((prev) => {
      if (!prev) return prev
      return {
        ...prev,
        lens: {
          ...prev.lens,
          webSearch: {
            ...prev.lens.webSearch!,
            ...updates,
          },
        },
      }
    })
  }, [setSettings])

  const loadingShellClass =
    variant === 'embedded'
      ? 'flex min-h-0 min-w-0 flex-1 items-center justify-center bg-[var(--theme-surface)]'
      : 'flex items-center justify-center h-full bg-[var(--theme-surface-soft)]'

  if (loading) {
    if (variant === 'embedded') {
      return (
        <div
          className={`settings-embedded kv flex min-h-0 min-w-0 flex-1 ${
            reserveTrafficLightSpace ? 'settings-embedded--traffic-safe' : ''
          }`}
        >
          {!hideNav && <aside className="settings-embedded-nav" onMouseDown={handleSettingsDragMouseDown} />}
          <main className="kv-content settings-embedded-main flex items-center justify-center">
            <div className="w-6 h-6 border-2 border-[var(--theme-surface-border)] border-t-[var(--text)] rounded-full animate-spin" />
          </main>
        </div>
      )
    }
    return (
      <div className={loadingShellClass}>
        <div className="w-6 h-6 border-2 border-[var(--theme-surface-border)] border-t-[var(--text)] rounded-full animate-spin" />
      </div>
    )
  }

  if (loadError || !settings) {
    // 加载失败：显示错误 + 重试按钮，禁止用户在不知情的情况下用合成默认值 Save 覆盖磁盘
    return (
      <div className={`${loadingShellClass} p-6`}>
        <div className="max-w-sm w-full bg-[var(--theme-surface)] rounded-xl shadow-sm border border-[var(--theme-surface-border)] p-5 text-center">
          <div className="text-[14px] font-semibold text-[var(--text)] mb-1">
            {lang === 'zh' ? '加载设置失败' : 'Failed to load settings'}
          </div>
          <div className="text-[11px] text-[var(--danger)] mb-4 break-all" title={loadError}>
            {loadError}
          </div>
          <div className="flex gap-2 justify-center">
            <Button variant="primary" size="sm"
              onClick={() => setReloadKey((k) => k + 1)}
              className="flex items-center gap-1.5"
              data-tauri-drag-region="false"
            >
              <RefreshCw size={12} />
              {lang === 'zh' ? '重试' : 'Retry'}
            </Button>
            <Button size="sm" variant="ghost"
              onClick={onClose}
              data-tauri-drag-region="false"
            >
              {t.cancel}
            </Button>
          </div>
        </div>
      </div>
    )
  }

  // These values come from the canonical backend response. Do not synthesize persisted defaults
  // in the webview: legacy omissions are migrated before get_settings returns.
  const lensDefaults = defaultPrompts?.lensPrompts?.[settings.lens.defaultLanguage === 'en' ? 'en' : 'zh']
  const chatLangKey = settings.chat.defaultLanguage === 'en' ? 'en' : 'zh'
  const chatDefaults = defaultPrompts?.chatPrompts?.[chatLangKey]
  const chatConfig = settings.chat
  const chatMemory = settings.chatMemory
  const effectiveChatMaxOutput = resolveEffectiveChatMaxOutput(settings, chatConfig.maxOutputTokens)
  const chatMaxOutputSourceLabel = effectiveChatMaxOutput.source === 'override'
    ? (lang === 'zh' ? '模型参数' : 'Model override')
    : effectiveChatMaxOutput.source === 'database'
      ? (lang === 'zh' ? '内置模型库' : 'Model database')
      : (lang === 'zh' ? '兜底设置' : 'Fallback setting')
  const chatMaxOutputModelLabel = effectiveChatMaxOutput.model
    ? (effectiveChatMaxOutput.provider?.name
      ? `${effectiveChatMaxOutput.provider.name} / ${effectiveChatMaxOutput.model}`
      : effectiveChatMaxOutput.model)
    : (lang === 'zh' ? '未配置聊天模型' : 'No chat model configured')

  const zh = lang === 'zh'
  const isRemoteWeb = typeof document !== 'undefined' && document.documentElement.dataset.remoteWeb === '1'
  const remoteHiddenTabs = new Set(['hotkeys', 'computerControl', 'translate', 'lens', 'backup'])
  // 分组只决定导航里的排列；标签页 id 与各页内容不变。
  const allNavGroups = [
    {
      id: 'app',
      label: zh ? '通用' : 'General',
      items: [
        { id: 'general' as const, label: t.tabGeneral, icon: GeneralIcon },
        { id: 'themes' as const, label: zh ? '主题' : 'Themes', icon: Palette },
        { id: 'hotkeys' as const, label: t.tabHotkeys, icon: HotkeysIcon },
      ],
    },
    {
      id: 'models',
      label: zh ? '模型' : 'Models',
      items: [
        { id: 'providers' as const, label: zh ? '供应商' : 'Providers', icon: ProvidersIcon },
        { id: 'mixer' as const, label: t.tabMixer, icon: MixerIcon },
      ],
    },
    {
      id: 'agent',
      label: 'Agent',
      items: [
        { id: 'chat' as const, label: t.tabChatClient, icon: ChatIcon },
        { id: 'externalAgents' as const, label: t.tabExternalAgents, icon: CliIcon },
        { id: 'im' as const, label: t.chatNavIm, icon: MessageSquareMore },
        { id: 'remote' as const, label: zh ? '远程访问' : 'Remote Access', icon: Globe },
        { id: 'memory' as const, label: t.tabMemory, icon: MemoryIcon },
        { id: 'webSearch' as const, label: t.tabWebSearch, icon: WebSearchIcon },
        { id: 'computerControl' as const, label: zh ? '电脑操控' : 'Computer control', icon: ComputerIcon },
        { id: 'hooks' as const, label: t.tabHooks, icon: HooksIcon },
        { id: 'plugins' as const, label: t.chatNavPlugins, icon: PluginIcon },
      ],
    },
    {
      id: 'screen',
      label: zh ? '屏幕工具' : 'Screen tools',
      items: [
        { id: 'translate' as const, label: t.tabTranslation, icon: TranslateIcon },
        { id: 'lens' as const, label: t.lensTabLabel, icon: LensIcon },
      ],
    },
    {
      id: 'data',
      label: zh ? '数据' : 'Data',
      items: [
        { id: 'sessions' as const, label: t.tabSessions, icon: SessionsIcon },
        { id: 'usage' as const, label: zh ? '使用统计' : 'Usage', icon: UsageIcon },
        { id: 'backup' as const, label: zh ? '备份与同步' : 'Backup & sync', icon: CloudUpload },
      ],
    },
    {
      id: 'about',
      label: '',
      items: [
        { id: 'about' as const, label: zh ? '关于' : 'About', icon: AboutIcon },
      ],
    },
  ]
  const navGroups = isRemoteWeb
    ? allNavGroups
        .map((group) => ({ ...group, items: group.items.filter((item) => !remoteHiddenTabs.has(item.id)) }))
        .filter((group) => group.items.length > 0)
    : allNavGroups
  const displayTab = isRemoteWeb && remoteHiddenTabs.has(activeTab) ? 'general' : activeTab
  const pageMeta: Record<typeof activeTab, { title: string; subtitle: string; right?: string }> = {
    backup: {
      title: lang === 'zh' ? '备份与同步' : 'Backup & sync',
      subtitle: lang === 'zh' ? '管理本地备份、WebDAV 手动备份与恢复。' : 'Manage local backups, manual WebDAV backups, and restores.',
    },
    general: {
      title: t.tabGeneral,
      subtitle: zh ? '语言、字体、启动与通知。' : 'Language, fonts, startup, and notifications.',
    },
    themes: {
      title: lang === 'zh' ? '主题' : 'Themes',
      subtitle: lang === 'zh' ? '管理明暗色板，预览、编辑与分享自定义主题。' : 'Manage light and dark palettes. Preview, edit, and share custom themes.',
    },
    translate: {
      title: t.tabTranslation,
      subtitle: lang === 'zh' ? '输入翻译与快速翻译的语言、模型、OCR 和提示词。' : 'Language, model, OCR, and prompts for input and quick translation.',
    },
    hotkeys: {
      title: t.tabHotkeys,
      subtitle: lang === 'zh' ? '集中管理所有全局快捷键。' : 'Manage all global hotkeys in one place.',
    },
    lens: {
      title: t.lensTabLabel,
      subtitle: lang === 'zh' ? '视觉问答的快捷键、响应方式和提示词。' : 'Shortcut, response behavior, and prompts for visual Q&A.',
    },
    chat: {
      title: t.tabChatClient,
      subtitle: lang === 'zh'
        ? '内置运行时的工作目录、输出上限和系统提示词。'
        : 'Workspace, output limit, and system prompt for the built-in runtime.',
    },
    memory: {
      title: t.tabMemory,
      subtitle: lang === 'zh'
        ? '让 Agent 跨对话记住你的偏好与长期信息。'
        : 'Let the agent remember preferences and long-term facts across conversations.',
    },
    mixer: {
      title: t.tabMixer,
      subtitle: lang === 'zh'
        ? '为视觉、标题总结、上下文压缩、生图、子代理等任务指定模型。'
        : 'Pick models for vision, title summaries, context compression, image generation, and subagents.',
    },
    computerControl: {
      title: lang === 'zh' ? '电脑操控' : 'Computer control',
      subtitle: lang === 'zh' ? '管理桌面和浏览器操作工具。' : 'Manage desktop and browser control tools.',
    },
    externalAgents: {
      title: t.tabExternalAgents,
      subtitle: lang === 'zh'
        ? '本机的外部 CLI 代理：安装更新、供应商、模型与扩展。'
        : 'External CLI agents on this machine: install and update, providers, models, and extensions.',
    },
    im: {
      title: t.chatNavIm,
      subtitle: lang === 'zh'
        ? '为 Bot 接入飞书、企业微信、微信（个人）、QQ 与 Telegram，集中管理在线状态与陌生人配对。'
        : 'Connect Feishu, WeCom, WeChat, QQ, and Telegram to your Bots and manage pairing requests.',
    },
    remote: {
      title: zh ? '远程访问' : 'Remote Access',
      subtitle: zh
        ? '通过 SSH 隧道、局域网或 Tailscale 从浏览器连接本机，管理配对和设备。'
        : 'Connect from a browser over SSH, LAN, or Tailscale, and manage pairing and devices.',
    },
    hooks: {
      title: t.tabHooks,
      subtitle: t.hooksPageSubtitle,
    },
    plugins: {
      title: t.chatNavPlugins,
      subtitle: '',
    },
    sessions: {
      title: t.tabSessions,
      subtitle: t.chatSessionSubtitle,
    },
    webSearch: {
      title: t.tabWebSearch,
      subtitle: lang === 'zh'
        ? '搜索服务与密钥，以及对话和 Lens 的联网开关。'
        : 'Search services and keys, plus web access for chat and Lens.',
    },
    usage: {
      title: lang === 'zh' ? '使用统计' : 'Usage',
      subtitle: '',
    },
    providers: {
      title: zh ? '供应商' : 'Providers',
      subtitle: zh ? '接入模型服务：地址、密钥和可用模型。' : 'Connect model services: endpoint, keys, and available models.',
    },
    about: {
      title: lang === 'zh' ? '关于' : 'About',
      subtitle: lang === 'zh' ? '应用、版本和更新信息。' : 'Application, version, and update details.',
    },
  }
  const selectedProvider = settings.providers.find((provider) => provider.id === selectedProviderId) ?? settings.providers[0]
  const chatProvider = settings.providers.find((provider) => provider.id === settings.chatProviderId)
    ?? settings.providers.find((provider) => provider.id === settings.lens?.providerId)
    ?? settings.providers.find((provider) => provider.id === settings.translatorProviderId)

  const categoryNav =
    variant === 'embedded' ? (
      <>
        <nav className="settings-embedded-nav-list settings-embedded-nav-list--header">
          <SidebarNavItem
            onClick={() => handleCloseRequest()}
            icon={<ArrowLeft size={18} strokeWidth={1.75} />}
            label={lang === 'zh' ? '返回对话' : 'Back to chat'}
          />
        </nav>
        <nav ref={embeddedNavListRef} className="settings-embedded-nav-list custom-scrollbar">
          {navGroups.map((group) => (
            <div key={group.id} className="settings-nav-group" role="group" aria-label={group.label || undefined}>
              {group.label && <div className="settings-nav-group-title">{group.label}</div>}
              {group.items.map((item) => {
                const Icon = item.icon
                return (
                  <SidebarNavItem
                    key={item.id}
                    onClick={() => selectTab(item.id)}
                    active={displayTab === item.id}
                    icon={<Icon size={18} strokeWidth={1.75} />}
                    label={item.label}
                  />
                )
              })}
            </div>
          ))}
        </nav>
      </>
    ) : (
      <>
        <nav className="kv-nav">
          {navGroups.map((group) => (
            <div key={group.id} className="settings-nav-group" role="group" aria-label={group.label || undefined}>
              {group.label && <div className="settings-nav-group-title">{group.label}</div>}
              {group.items.map((item) => {
                const Icon = item.icon
                return (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => selectTab(item.id)}
                    className={`kv-nav-item ${displayTab === item.id ? 'active' : ''}`}
                    data-tauri-drag-region="false"
                  >
                    <Icon strokeWidth={1.7} />
                    <span>{item.label}</span>
                  </button>
                )
              })}
            </div>
          ))}
        </nav>

        <div className="kv-nav-spacer" />
      </>
    )

  const isPluginsTab = activeTab === 'plugins'
  const settingsMain = (
        <main className={`kv-content ${variant === 'embedded' ? 'settings-embedded-main' : ''}${activeTab === 'sessions' ? ' kv-content--wide' : activeTab === 'usage' ? ' kv-content--usage' : isPluginsTab ? ' kv-content--plugins' : ''}`}>
          {isPluginsTab ? (
            <div className="settings-plugins-drag-strip" onMouseDown={handleSettingsDragMouseDown} />
          ) : (
            <header
              className={`kv-page-header ${variant === 'embedded' ? 'settings-embedded-header' : ''}${activeTab === 'usage' ? ' kv-page-header--usage' : ''}`}
              onMouseDown={handleSettingsDragMouseDown}
            >
              <div className={activeTab === 'usage' ? 'settings-usage-title' : undefined}>
                <div className={activeTab === 'usage' ? 'usage-header-bar' : 'flex items-center gap-3'}>
                  <div className="kv-page-title">{pageMeta[displayTab].title}</div>
                  {activeTab === 'usage' && (
                    <>
                      <div className="usage-nav-tabs" role="tablist" aria-label={pageMeta.usage.title} data-tauri-drag-region="false">
                        {([
                          { id: 'app' as const, label: lang === 'zh' ? '应用用量' : 'App usage' },
                          { id: 'limits' as const, label: t.cliLimitsTitle },
                          { id: 'calls' as const, label: lang === 'zh' ? '调用明细' : 'Call details' },
                          { id: 'debug' as const, label: lang === 'zh' ? '请求调试' : 'Request debug' },
                        ]).map(option => (
                          <button
                            key={option.id}
                            type="button"
                            role="tab"
                            aria-selected={usageView === option.id}
                            className={`usage-nav-tab${usageView === option.id ? ' active' : ''}`}
                            onClick={() => setUsageView(option.id)}
                            data-tauri-drag-region="false"
                          >
                            {option.label}
                          </button>
                        ))}
                      </div>
                      <div ref={setUsageHeaderActionsHost} className="usage-header-actions" data-tauri-drag-region="false" />
                    </>
                  )}
                </div>
                {pageMeta[displayTab].subtitle ? (
                  <div className="kv-page-sub">{pageMeta[displayTab].subtitle}</div>
                ) : null}
              </div>
              {pageMeta[displayTab].right ? <div className="kv-page-header-right">{pageMeta[displayTab].right}</div> : null}
            </header>
          )}

          <div
            className={`kv-scroll custom-scrollbar ${variant === 'embedded' ? 'settings-embedded-scroll' : ''}${activeTab === 'sessions' || isPluginsTab ? ' kv-scroll--fill' : ''}${isPluginsTab ? ' kv-scroll--plugins' : ''}`}
          >
            {!isRemoteWeb && activeTab === 'backup' && <BackupSection controller={settingsBackup} lang={lang} />}

            {activeTab === 'themes' && (
              <ThemeTab settings={settings} lang={lang} draft={themeDraft}
                onDraftChange={setThemeDraft} onCommit={commitThemeSettings} />
            )}
            {/* ===== 基础设置标签页 ===== */}
            {displayTab === 'general' && (
              <>
                <AppearanceGroup
                  settings={settings}
                  t={t}
                  lang={lang}
                  systemFonts={systemFonts}
                  uiFontPxInput={uiFontPxInput}
                  onUpdateSettings={updateSettings}
                  onUiFontPxInputChange={setUiFontPxInput}
                  onCommitUiFontPx={commitUiFontPx}
                />

                <BehaviorGroup
                  settings={settings}
                  t={t}
                  lang={lang}
                  onUpdateSettings={updateSettings}
                  hideStartupWindow={isRemoteWeb}
                />

                <NetworkProxyGroup
                  settings={settings}
                  lang={lang}
                  customDraft={customProxyDraft}
                  onCustomDraftChange={setCustomProxyDraft}
                  onUpdateSettings={updateSettings}
                />

                <SettingsGroup title={lang === 'zh' ? '其他' : 'Other'}>
                  <SettingRow
                    label={lang === 'zh' ? '首次使用引导' : 'Setup wizard'}
                    description={t.onboardingRestartDesc}
                  >
                    <Button
                      size="sm"
                      onClick={() => void onboarding.restart()}
                      disabled={onboarding.busy}
                      data-tauri-drag-region="false"
                    >
                      {t.onboardingRestart}
                    </Button>
                    {onboarding.error && <span className="text-[12px] text-[var(--danger)]" role="status">{onboarding.error}</span>}
                  </SettingRow>
                </SettingsGroup>

                {!isRemoteWeb && permissions.status?.platform === 'macos' && (
                  <PermissionsGroup
                    t={t}
                    permissionStatus={permissions.status}
                    permissionsLoading={permissions.loading}
                    onOpenPermissionSettings={permissions.open}
                    onRefreshPermissions={permissions.refresh}
                  />
                )}
              </>
            )}

            {/* ===== 翻译设置标签页 ===== */}
            {!isRemoteWeb && activeTab === 'translate' && (
              <>
                <TranslateTab
                  settings={settings}
                  t={t}
                  lang={lang}
                  defaultPrompts={defaultPrompts}
                  onUpdateSettings={updateSettings}
                />

                <ScreenshotTranslationSettings
                  settings={settings}
                  isMac={isMac}
                  hasSystemOcr={hasSystemOcr}
                  defaultPrompts={defaultPrompts}
                  rapidOcrStatus={ocrDownloads.rapidStatus}
                  rapidOcrDownloadState={ocrDownloads.rapidDownloadState}
                  rapidOcrDownloadError={ocrDownloads.rapidDownloadError}
                  replacePackStatus={ocrDownloads.replaceStatus}
                  replacePackDownloadState={ocrDownloads.replaceDownload.downloadState}
                  replacePackDownloadError={ocrDownloads.replaceDownload.error}
                  replacePackProgress={ocrDownloads.replaceDownload.progress}
                  t={t}
                  onUpdate={updateScreenshotTranslation}
                  onRefreshRapidOcrStatus={ocrDownloads.refreshRapid}
                  onDownloadRapidOcr={ocrDownloads.downloadRapid}
                  onRefreshReplacePack={ocrDownloads.refreshReplace}
                  onDownloadReplacePack={ocrDownloads.downloadReplace}
                />
              </>
            )}

            {/* ===== 快捷键标签页：集中所有全局热键 ===== */}
            {!isRemoteWeb && activeTab === 'hotkeys' && (
              <HotkeysTab
                settings={settings}
                t={t}
                recordingTarget={recordingTarget}
                onToggleRecording={hotkeyRecorder.toggle}
                conflictMessageFor={conflictMessageFor}
                hotkeyConflicts={hotkeyConflicts}
                onUpdateSettings={updateSettings}
                onUpdateScreenshotTranslation={updateScreenshotTranslation}
                onUpdateScreenshotAnnotate={updateScreenshotAnnotate}
                onUpdateLens={updateLens}
              />
            )}

            {/* ===== Lens 标签页 ===== */}
            {!isRemoteWeb && activeTab === 'lens' && (
              <LensTab
                settings={settings}
                t={t}
                lang={lang}
                lensDefaults={lensDefaults}
                onUpdateSettings={updateSettings}
                onUpdateLens={updateLens}
              />
            )}

            {/* ===== AI 客户端标签页 ===== */}
            {activeTab === 'chat' && (
              <ChatTab
                settings={settings}
                t={t}
                lang={lang}
                chatConfig={chatConfig}
                chatTools={settings.chatTools}
                chatDefaults={chatDefaults}
                effectiveChatMaxOutput={effectiveChatMaxOutput}
                chatMaxOutputSourceLabel={chatMaxOutputSourceLabel}
                chatMaxOutputModelLabel={chatMaxOutputModelLabel}
                onUpdateChat={updateChat}
                onUpdateVoice={updateVoice}
                onUpdateNativeTools={updateNativeTools}
              />
            )}

            {/* ===== 记忆标签页 ===== */}
            {activeTab === 'memory' && (
              <MemoryTab
                lang={lang}
                chatMemory={chatMemory}
                memoryDir={memoryEditor.view.dir}
                memoryError={memoryEditor.view.error}
                memorySuccess={memoryEditor.view.success}
                memoryLoading={memoryEditor.view.loading}
                memorySavingLayer={memoryEditor.view.savingLayer}
                memoryDrafts={memoryEditor.view.drafts}
                memorySnapshots={memoryEditor.view.snapshots}
                onUpdateChatMemory={updateChatMemory}
                onRefresh={(layer) => void memoryEditor.refresh(layer)}
                onOpenFolder={() => void memoryEditor.openFolder()}
                onDraftChange={memoryEditor.edit}
                onSaveLayer={(layer) => void memoryEditor.save(layer)}
              />
            )}

            {/* ===== 混音器标签页 ===== */}
            {activeTab === 'mixer' && (
              <MixerTab
                settings={settings}
                t={t}
                lang={lang}
                chatTools={settings.chatTools}
                hasChatProvider={Boolean(chatProvider)}
                defaultPromptOptimize={defaultPrompts?.promptOptimizePrompts?.[lang] ?? ''}
                onUpdateDefaultModel={updateDefaultModel}
                onUpdateChatTools={updateChatTools}
                onUpdateChat={updateChat}
              />
            )}

            {activeTab === 'externalAgents' && (
              <ExternalAgentsSettings
                lang={lang}
                settings={settings}
                updateChat={updateChat}
              />
            )}

            {activeTab === 'im' && (
              <ImChannelsTab lang={lang} />
            )}

            {activeTab === 'remote' && (
              isRemoteWeb ? <KivioLinkEnvironmentsSection lang={lang} /> : <RemoteAccessTab lang={lang} />
            )}

            {!isRemoteWeb && activeTab === 'computerControl' && (
              <ComputerControlTab lang={lang} tools={settings.chatTools} onChange={updateChatTools} />
            )}

            {/* ===== Hooks 标签页（对话生命周期） ===== */}
            {activeTab === 'hooks' && (
              <HooksTab
                lang={lang}
                hooks={settings.chatTools.hooks ?? []}
                onChange={(hooks) => updateChatTools({ hooks })}
              />
            )}

            {activeTab === 'plugins' && renderPluginCenter && (
              <LangContext.Provider value={lang}>
                {renderPluginCenter(lang)}
              </LangContext.Provider>
            )}

            {activeTab === 'sessions' && renderSessionCenter?.(lang)}

            {/* ===== 网络搜索标签页 ===== */}
            {activeTab === 'webSearch' && (
              <WebSearchPanel
                t={t}
                webSearch={settings.lens?.webSearch}
                onChange={updateLensWebSearch}
              />
            )}

            {/* ===== 使用统计 ===== */}
            {activeTab === 'usage' && (
              usageView === 'debug' ? (
                <RequestDebugPanel
                  lang={lang}
                  enabled={settings.chatTools.requestDebugEnabled ?? false}
                  onToggleEnabled={(v) => updateChatTools({ requestDebugEnabled: v })}
                />
              ) : usageView === 'limits' ? (
                <UsageLimitsPanel
                  lang={lang}
                  providers={settings.providers}
                  providerIcons={settings.providerIcons}
                  headerActionsHost={usageHeaderActionsHost}
                />
              ) : (
                <UsageStatsPanel
                  key={usageView}
                  lang={lang}
                  view={usageView}
                  providers={settings.providers}
                  providerIcons={settings.providerIcons}
                />
              )
            )}

            {/* ===== 模型管理标签页 ===== */}
            {activeTab === 'providers' && (
              <ProvidersTab
                settings={settings}
                t={t}
                lang={lang}
                selectedProvider={selectedProvider}
                gzipInfoOpen={gzipInfoOpen}
                onSelectProvider={providerModals.select}
                onReorderProviders={reorderProviders}
                onAddProvider={addProvider}
                onAddProviderFromPreset={addProviderFromPreset}
                onUpdateProvider={updateProvider}
                onSetProviderIcon={setProviderIcon}
                onRequestDeleteProvider={providerModals.requestDelete}
                onToggleGzipInfo={(id) => setGzipInfoOpen((prev) => {
                  const next = new Set(prev)
                  if (next.has(id)) next.delete(id)
                  else next.add(id)
                  return next
                })}
                onOpenModelPicker={openModelPicker}
                onFetchModels={providerCatalog.fetchModels}
                onOpenModelTest={providerModals.openTest}
                onOpenModelDrawer={providerModals.openDrawer}
                onRemoveEnabledModel={removeEnabledModel}
              />
            )}

            {/* ===== 关于标签页 ===== */}
            {activeTab === 'about' && (() => {
              const highlightsLabel = resolveReleaseHighlightsLabel?.(appVersion, lang)
              return (
                <>
                  <AppInfoGroup
                    t={t}
                    lang={lang}
                    appVersion={appVersion}
                    releaseHighlightsLabel={highlightsLabel}
                    onOpenReleaseHighlights={highlightsLabel && onOpenReleaseHighlights ? () => onOpenReleaseHighlights(appVersion) : undefined}
                  />

                  <UpdateGroup
                  settings={settings}
                  t={t}
                  update={{
                    status: updates.status,
                    info: updates.info,
                    downloadState: updates.downloadState,
                    downloadPercent: updates.downloadPercent,
                    downloadError: updates.downloadError,
                  }}
                  onUpdateSettings={updateSettings}
                  onCheck={updates.check}
                  onDownloadAndInstall={updates.downloadAndInstall}
                  onInstall={updates.install}
                  onOpenReleasePage={updates.openReleasePage}
                  onOpenGithubReleases={updates.openGithubReleases}
                  onDismiss={updates.dismiss}
                  renderReleaseNotes={renderReleaseNotes}
                />
                </>
              )
            })()}
          </div>

          <ErrorNotice message={visibleSaveError} />
          <ErrorNotice message={visibleSaveError ? null : saveWarning} tone="warning" />

        </main>
  )

  const modelPickerProvider =
    modelPickerProviderId && settings
      ? settings.providers.find((p) => p.id === modelPickerProviderId)
      : undefined

  const settingsModals = (
    <>
      {modelPickerProvider && (
        <ProviderModelsPicker
          provider={modelPickerProvider}
          lang={lang}
          labels={{
            title: lang === 'zh' ? '模型' : 'Models',
            searchPlaceholder: lang === 'zh' ? '搜索模型 ID 或名称' : 'Search model ID or name',
            fetchModels: t.fetchModels,
            fetching: t.fetching,
            addModel: t.addModel,
            manualAddModel: t.manualAddModel,
            noModels: lang === 'zh' ? '没有可用模型。点刷新重试，或手动添加。' : 'No models yet. Refresh or add one manually.',
            noSearchResults: lang === 'zh' ? '没有匹配的模型' : 'No matching models',
            enabled: lang === 'zh' ? '已启用' : 'On',
            addAllModels: lang === 'zh' ? '添加当前列表中的全部模型' : 'Add all models in the current list',
            close: lang === 'zh' ? '关闭' : 'Close',
          }}
          fetching={providerCatalog.fetchingProviderIds.has(modelPickerProvider.id)}
          onClose={providerModals.closePicker}
          onFetch={() => void providerCatalog.fetchModels(modelPickerProvider.id)}
          onAdd={(model) => addEnabledModel(modelPickerProvider.id, model)}
          onAddAll={(models) => addAllEnabledModels(modelPickerProvider.id, models)}
          onRemove={(model) => removeEnabledModel(modelPickerProvider.id, model)}
        />
      )}
      {/* 模型详情抽屉 */}
      {drawerModel && settings && (
        <ModelDetailDrawer
          modelName={drawerModel.model}
          provider={settings.providers.find(p => p.id === drawerModel.providerId)}
          overrides={settings.providers.find(p => p.id === drawerModel.providerId)?.modelOverrides}
          lang={lang}
          onClose={providerModals.closeDrawer}
          onSave={(modelName, info) => {
            saveModelOverride(drawerModel.providerId, modelName, info)
            providerModals.closeDrawer()
          }}
          onReset={(modelName) => resetModelOverride(drawerModel.providerId, modelName)}
        />
      )}
      {modelTestProviderId && settings && (() => {
        const p = settings.providers.find(pv => pv.id === modelTestProviderId)
        if (!p) return null
        return (
          <ProviderModelTestModal
            providerId={p.id}
            baseUrl={p.baseUrl}
            apiKeys={p.apiKeys}
            disabledKeyIndices={p.disabledKeyIndices}
            apiFormat={p.apiFormat}
            request={p.request}
            models={p.enabledModels}
            lang={lang}
            onClose={providerModals.closeTest}
          />
        )
      })()}
      {/* 删除提供商确认弹窗 */}
      {confirmDeleteProviderId && (
        <div className="kv-modal-backdrop" data-tauri-drag-region="false">
          <div className="kv-modal space-y-3">
            <h3 className="text-[14px] font-semibold">{t.confirmDeleteProvider}</h3>
            <p className="kv-panel-body">{t.confirmDeleteProviderDesc}</p>
            <div className="flex justify-end gap-2 pt-1">
              <Button
                onClick={providerModals.cancelDelete}
                data-tauri-drag-region="false"
              >
                {t.cancel}
              </Button>
              <Button
                variant="danger"
                onClick={() => {
                  if (confirmDeleteProviderId) deleteProvider(confirmDeleteProviderId)
                  providerModals.cancelDelete()
                }}
                data-tauri-drag-region="false"
              >
                {t.deleteProvider}
              </Button>
            </div>
          </div>
        </div>
      )}
    </>
  )

  const focusHandlers = {
    onPointerEnter: requestWindowFocus,
    onPointerMove: requestWindowFocus,
    onPointerDownCapture: requestWindowFocus,
  }

  if (variant === 'embedded') {
    return (
      <div
        className={`settings-embedded kv flex min-h-0 min-w-0 flex-1 ${
          reserveTrafficLightSpace ? 'settings-embedded--traffic-safe' : ''
        }`}
      >
        {!hideNav && (
          <aside className="settings-embedded-nav" onMouseDown={handleSettingsDragMouseDown}>
            {categoryNav}
            {navFooter ? <div className="settings-embedded-nav-footer">{navFooter}</div> : null}
          </aside>
        )}
        {settingsMain}
        {settingsModals}
      </div>
    )
  }

  return (
    <div className="kv kv-window" {...focusHandlers}>
      <div className="kv-titlebar" onMouseDown={handleSettingsDragMouseDown}>
        <div className="kv-titlebar-spacer" aria-hidden="true" />
        <div className="kv-title">{t.settings}</div>
        <button
          type="button"
          onClick={() => handleCloseRequest()}
          className="kv-titlebar-close"
          data-tauri-drag-region="false"
          aria-label={t.cancel}
        >
          <X size={13} strokeWidth={2.2} />
        </button>
      </div>

      <div className="kv-body">
        <aside className="kv-sidebar">
          <div className="kv-sidebar-brand" onMouseDown={handleSettingsDragMouseDown}>
            <div className="kv-sidebar-brand-mark">
              <img src="/icon.png" alt="" aria-hidden="true" />
            </div>
            <div className="kv-sidebar-brand-name">Kivio Desktop</div>
            <div className="kv-sidebar-brand-ver">v{appVersion}</div>
          </div>
          {categoryNav}
        </aside>
        {settingsMain}
      </div>
      {settingsModals}
    </div>
  )
})
