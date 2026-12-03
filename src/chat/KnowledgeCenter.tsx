import { ErrorNotice } from '../components/AppNotice'
import { FileIcon } from '../components/FileIcon'
import { useModelDatabase } from '../data/useModelDatabase'
// 知识库中心页（扩展 → 知识库）：与任务/插件中心同级同语汇的独立页面。
// 库列表卡片网格 + 库详情（导入/进度/重建）+ 检索测试 + RAG 设置。
import { useCallback, useEffect, useRef, useState, type CSSProperties } from 'react'
import { open } from '@tauri-apps/plugin-dialog'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import {
  AlertCircle,
  ArrowLeft,
  CheckCircle2,
  Library,
  Link2,
  Loader2,
  Pencil,
  Plus,
  RefreshCw,
  Trash2,
  Upload,
} from 'lucide-react'
import {
  isTauriRuntime,
  type DocumentProcessingConfig,
  type KnowledgeBaseConfig,
  type ModelProvider,
  type Settings,
} from '../api/tauri'
import { getSettingsCached, updateSettingsCached } from '../api/settingsCache'
import { Button, IconButton } from '../components/Button'
import { confirmDialog } from '../components/dialogQueue'
import { Input, Select } from '../settings/public/controls'
import { resolveModelInfo } from '../data/modelMatching'
import { KnowledgeRagPanel } from '../settings/public/knowledge'
import { useLang, useT } from '../components/i18n'
import { RetrievalTestPanel } from './RetrievalTestPanel'
import {
  kbCreateLibrary,
  kbDeleteDocument,
  kbDeleteLibrary,
  kbImportUrl,
  kbListDocuments,
  kbListLibraries,
  kbRenameLibrary,
  kbReindexLibrary,
  kbSetEmbedBatchSize,
  kbUpdateEmbedding,
  kbUploadDocument,
  onKbIndex,
  type KnowledgeDocument,
  type KnowledgeLibrary,
} from './knowledgeBase'
import './market/market.css'
import './centerPages.css'

const UPLOAD_EXTS = ['txt', 'text', 'log', 'csv', 'tsv', 'md', 'markdown', 'mdown', 'mkd', 'pdf', 'docx', 'xlsx', 'html', 'htm', 'png', 'jpg', 'jpeg', 'webp', 'bmp', 'tif', 'tiff', 'gif']

// embedding 请求批次：默认值 + 滑块范围，与后端 ingest::DEFAULT_EMBED_BATCH 及 1..=128 夹取一致。
const EMBED_BATCH_DEFAULT = 64
const EMBED_BATCH_MIN = 1
const EMBED_BATCH_MAX = 128

// Embedding 模型选择器：从 provider 的 enabledModels 取候选，并保留悬空绑定可见。
function EmbeddingModelPicker({
  providers,
  providerId,
  model,
  onChange,
  showBadges = true,
}: {
  providers: ModelProvider[]
  providerId: string
  model: string
  onChange: (providerId: string, model: string) => void
  showBadges?: boolean
}) {
  const t = useT()
  useModelDatabase()
  const enabled = providers.filter((p) => p.enabled !== false)
  const selected = enabled.find((p) => p.id === providerId)
  const options = [
    { value: '', label: t.chatKnowledgeSelectProvider },
    ...enabled.map((p) => ({ value: p.id, label: p.name || p.id })),
  ]
  if (providerId && !options.some((o) => o.value === providerId)) {
    const known = providers.find((p) => p.id === providerId)
    const label = known
      ? `${known.name || known.id}${known.enabled === false ? `（${t.externalAgentsDisabledGroup}）` : ''}`
      : t.chatKnowledgeProviderDeleted
    options.unshift({ value: providerId, label })
  }

  // 只列具备 embedding 能力的模型（capabilities.embedding 或有 dimensions，与下方 isEmbedding 同源）；
  // 当前已选模型即使不符也由下方回退保留可见。
  const configuredModels = (selected?.enabledModels ?? []).filter((m) => {
    const mi = resolveModelInfo(m.trim(), selected?.modelOverrides)
    return Boolean(mi.capabilities?.embedding || mi.dimensions)
  })
  const modelOptions = [
    { value: '', label: t.chatKnowledgeSelectEmbeddingModel },
    ...configuredModels.map((m) => ({ value: m, label: m })),
  ]
  if (model && !modelOptions.some((o) => o.value === model)) {
    modelOptions.push({ value: model, label: model })
  }

  const info = model.trim() ? resolveModelInfo(model.trim(), selected?.modelOverrides) : null
  const isEmbedding = Boolean(info?.capabilities?.embedding || info?.dimensions)
  const ctxLabel = (n?: number) => (!n ? null : n >= 1000 ? `${Math.round(n / 1000)}K` : `${n}`)
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        <Select className="w-44" value={providerId} onChange={(pid) => onChange(pid, '')} options={options} />
        <Select className="w-64" value={model} onChange={(m) => onChange(providerId, m)} options={modelOptions} />
      </div>
      {showBadges && isEmbedding && (
        <div className="flex flex-wrap items-center gap-1.5">
          <span className="kv-ext-pill kv-ext-pill--accent">
            {t.chatKnowledgeEmbeddingBadge}
          </span>
          {info?.multilingual && <span className="kv-ext-pill">{t.chatKnowledgeMultilingual}</span>}
          {info?.dimensions ? <span className="kv-ext-pill">{t.chatKnowledgeDimensions.replace('{n}', String(info.dimensions))}</span> : null}
          {ctxLabel(info?.contextWindow) ? <span className="kv-ext-pill">{ctxLabel(info?.contextWindow)}</span> : null}
          <span className="kv-ext-pill">RAG</span>
        </div>
      )}
    </div>
  )
}

type Progress = { kbId: string; indexed: number; total: number }

function DocRow({
  doc,
  progress,
  onDelete,
  onRetry,
  onRefresh,
  busy,
}: {
  doc: KnowledgeDocument
  progress?: Progress
  onDelete: () => void
  onRetry: () => void
  onRefresh?: () => void
  busy: boolean
}) {
  const t = useT()
  const lang = useLang()
  const indexing = doc.status === 'indexing' || Boolean(progress)
  // 有 total 才是「向量化」阶段（可确定进度）；total 未知＝还在解析/OCR（不确定进度）。
  const determinate = indexing && !!progress && progress.total > 0
  const pct = determinate ? Math.round((progress!.indexed / progress!.total) * 100) : 0
  return (
    <div className="px-3.5 py-2.5 text-[13px]">
      <div className="flex items-center gap-2.5">
        <FileIcon name={doc.name} size={15} className="shrink-0" />
        <span className="min-w-0 flex-1 truncate text-[var(--text)]" title={doc.name}>
          {doc.name}
          {doc.sourceUrl && (
            <span className="ml-2 text-xs text-[var(--text-muted)]" title={doc.sourceUrl}>
              {doc.sourceUrl} · {new Date(doc.createdAt * 1000).toLocaleDateString()}
            </span>
          )}
        </span>
        {indexing && (
          <span className="flex items-center gap-1 text-xs text-[var(--accent)]">
            <Loader2 size={12} className="animate-spin" />
            {determinate ? `${progress!.indexed}/${progress!.total}` : t.chatKnowledgeProcessing}
          </span>
        )}
        {!indexing && doc.status === 'ready' && (
          <span className="flex items-center gap-1 text-xs text-[var(--success)]">
            <CheckCircle2 size={12} /> {t.chatKnowledgeChunks.replace('{n}', String(doc.chunkCount))}
          </span>
        )}
        {!indexing && doc.status === 'error' && (
          <span className="flex items-center gap-1 text-xs text-[var(--danger)]" title={doc.error ?? ''}>
            <AlertCircle size={12} /> {t.chatBgStatusFailed}
          </span>
        )}
        {!indexing && doc.status === 'error' && (
          <IconButton size="sm" variant="ghost" disabled={busy} onClick={onRetry} label={lang === 'zh' ? '重试索引' : 'Retry indexing'}>
            <RefreshCw size={13} />
          </IconButton>
        )}
        {onRefresh && doc.status === 'ready' && (
          <IconButton size="sm" variant="ghost" disabled={busy} onClick={onRefresh} label={lang === 'zh' ? '检查网页更新' : 'Check for page updates'}>
            <RefreshCw size={13} />
          </IconButton>
        )}
        <IconButton size="sm" variant="ghost" disabled={busy} className="danger shrink-0" onClick={onDelete} label={`${t.chatDelete} ${doc.name}`} title={t.chatKnowledgeDeleteDocument}>
          <Trash2 size={13} />
        </IconButton>
      </div>
      {indexing && (
        <div className="mt-2 h-1 w-full overflow-hidden rounded-full bg-[var(--theme-surface-muted)]">
          {determinate ? (
            <div
              className="h-full rounded-full bg-[var(--accent)] transition-[width] duration-[var(--kv-dur-normal)] ease-[var(--kv-ease-out)]"
              style={{ width: `${pct}%` }}
            />
          ) : (
            // 解析/OCR 阶段无逐步进度：用脉动条表示「进行中但无确定百分比」。
            <div className="h-full w-1/3 animate-pulse rounded-full bg-[var(--accent)]/70" />
          )}
        </div>
      )}
    </div>
  )
}

function LibraryCard({
  lib,
  index,
  onOpen,
}: {
  lib: KnowledgeLibrary
  index: number
  onOpen: () => void
}) {
  const t = useT()
  return (
    <button
      type="button"
      onClick={onOpen}
      data-tauri-drag-region="false"
      style={{ '--chat-motion-delay': `${Math.min(index, 8) * 20}ms` } as CSSProperties}
      className="kv-ext-card chat-motion-fade-up group"
    >
      <div className="flex items-start justify-between gap-2">
        <span className="grid size-9 shrink-0 place-items-center rounded-[10px] bg-[var(--theme-surface-muted)] text-[var(--text-muted)]">
          <Library size={17} strokeWidth={1.75} />
        </span>
        <span className="kv-ext-pill shrink-0">
          {t.chatKnowledgeDocCount.replace('{n}', String(lib.docCount))}
        </span>
      </div>
      <div className="mt-3 min-w-0 flex-1">
        <div className="truncate text-[14px] font-semibold leading-tight text-[var(--text)]">
          {lib.name}
        </div>
        <p className="m-0 mt-1 truncate text-[12px] leading-[1.45] text-[var(--text-muted)]">
          {lib.embeddingModel || t.chatKnowledgeNoEmbeddingModel}
        </p>
      </div>
      <div className="kv-ext-card-foot text-[11.5px] tabular-nums text-[var(--text-faint)]">
        <span>{t.chatKnowledgeChunks.replace('{n}', String(lib.chunkCount))}</span>
        {lib.embeddingDim > 0 && <span>{t.chatKnowledgeDimensions.replace('{n}', String(lib.embeddingDim))}</span>}
      </div>
    </button>
  )
}

export function KnowledgeCenter() {
  const t = useT()
  const lang = useLang()
  const [settings, setSettings] = useState<Settings | null>(null)
  const [view, setView] = useState<'libraries' | 'rag' | 'test'>('libraries')
  const [libraries, setLibraries] = useState<KnowledgeLibrary[]>([])
  // null = 库列表网格；有值 = 库详情
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const [creating, setCreating] = useState(false)
  const [docs, setDocs] = useState<KnowledgeDocument[]>([])
  const [progress, setProgress] = useState<Record<string, Progress>>({})
  const [busy, setBusy] = useState(false)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState<string | null>(null)

  // 建库表单
  const [newName, setNewName] = useState('')
  const [newProviderId, setNewProviderId] = useState('')
  const [newModel, setNewModel] = useState('')

  // 选中库的 embedding 编辑草稿（改完点「应用并重建」才生效）
  const [editProviderId, setEditProviderId] = useState('')
  const [editModel, setEditModel] = useState('')
  const [batchDraft, setBatchDraft] = useState(EMBED_BATCH_DEFAULT)

  const [urlInput, setUrlInput] = useState('')
  const [renaming, setRenaming] = useState(false)
  const [renameDraft, setRenameDraft] = useState('')
  const [dragActive, setDragActive] = useState(false)

  const providers = settings?.providers ?? []
  const selected = libraries.find((l) => l.id === selectedId) ?? null
  const embedder = providers.find((provider) => provider.id === selected?.embeddingProviderId)
  const processing = settings?.documentProcessing
  const activeParser = processing?.providers.find((provider) => provider.enabled && provider.id === processing.activeProcessor)
  const fallbackParser = processing?.fallbackToThirdParty
    ? processing.providers.find((provider) => provider.enabled)
    : undefined
  const parser = activeParser ?? fallbackParser

  const loadSettings = useCallback(async () => {
    try {
      setSettings(await getSettingsCached())
    } catch (e) {
      setError(String(e))
    }
  }, [])

  // RAG 配置持久化：读 fresh 再合并保存（同 McpCenter，避免覆盖后端 OAuth 刷新等旁路写）。
  const persistSettingsPatch = useCallback((patch: Partial<Settings>) => {
    setSettings((prev) => (prev ? { ...prev, ...patch } : prev))
    void (async () => {
      try {
        const saved = await updateSettingsCached((fresh) => ({ ...fresh, ...patch }))
        setSettings(saved)
      } catch (e) {
        setError(String(e))
      }
    })()
  }, [])

  const ragEnabled = settings?.chatTools?.nativeTools?.knowledgeSearch !== false
  const toggleRag = useCallback((v: boolean) => {
    void (async () => {
      try {
        const saved = await updateSettingsCached((fresh) => ({
          ...fresh,
          chatTools: {
            ...fresh.chatTools,
            nativeTools: { ...fresh.chatTools.nativeTools, knowledgeSearch: v },
          },
        }))
        setSettings(saved)
      } catch (e) {
        setError(String(e))
      }
    })()
  }, [])

  const refreshLibraries = useCallback(async () => {
    try {
      setLibraries(await kbListLibraries())
    } catch (e) {
      setError(String(e))
    } finally {
      setLoading(false)
    }
  }, [])

  const refreshDocs = useCallback(async (kbId: string) => {
    try {
      setDocs(await kbListDocuments(kbId))
    } catch (e) {
      setError(String(e))
    }
  }, [])

  useEffect(() => {
    void loadSettings()
    void refreshLibraries()
  }, [loadSettings, refreshLibraries])

  useEffect(() => {
    if (selectedId) void refreshDocs(selectedId)
    else setDocs([])
  }, [selectedId, refreshDocs])

  // 选中库变化时，把 embedding 草稿重置为该库当前配置。
  useEffect(() => {
    setEditProviderId(selected?.embeddingProviderId ?? '')
    setEditModel(selected?.embeddingModel ?? '')
    setBatchDraft(selected?.embedBatchSize ? selected.embedBatchSize : EMBED_BATCH_DEFAULT)
    setRenaming(false)
  }, [selected?.id, selected?.embeddingProviderId, selected?.embeddingModel, selected?.embedBatchSize])

  const commitBatchSize = useCallback(
    async (kbId: string, size: number) => {
      try {
        await kbSetEmbedBatchSize(kbId, size)
        await refreshLibraries()
      } catch (e) {
        setError(String(e))
      }
    },
    [refreshLibraries],
  )

  // 实时索引进度：更新进度条；终态时刷新文档+库计数。
  const selectedRef = useRef<string | null>(null)
  selectedRef.current = selectedId
  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined
    void onKbIndex((ev) => {
      setProgress((previous) => {
        if (ev.status === 'indexing') {
          return { ...previous, [ev.docId]: { kbId: ev.kbId, indexed: ev.indexed, total: ev.total } }
        }
        if (!ev.docId) {
          return Object.fromEntries(Object.entries(previous).filter(([, progress]) => progress.kbId !== ev.kbId))
        }
        const next = { ...previous }
        delete next[ev.docId]
        return next
      })
      if (ev.status !== 'indexing') {
        if (ev.kbId === selectedRef.current) void refreshDocs(ev.kbId)
        void refreshLibraries()
      }
    }).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    })
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [refreshDocs, refreshLibraries])

  const handleCreate = async () => {
    if (!newName.trim() || !newProviderId || !newModel) {
      setError(t.chatKnowledgeCreateError)
      return
    }
    setBusy(true)
    setError(null)
    try {
      const lib = await kbCreateLibrary(newName.trim(), newProviderId, newModel)
      setNewName('')
      setCreating(false)
      await refreshLibraries()
      setSelectedId(lib.id)
    } catch (e) {
      setError(String(e))
    } finally {
      setBusy(false)
    }
  }

  // 导入一批文件路径：每个独立 try，一个失败不拖累其余，最后统一报告。
  const uploadPaths = useCallback(
    async (kbId: string, paths: string[]) => {
      if (paths.length === 0) return
      setBusy(true)
      setError(null)
      const failures: string[] = []
      for (const path of paths) {
        try {
          await kbUploadDocument(kbId, path)
        } catch (e) {
          const name = path.split(/[\\/]/).pop() || path
          failures.push(`${name}: ${e}`)
        }
      }
      await refreshDocs(kbId).catch(() => {})
      await refreshLibraries()
      setBusy(false)
      if (failures.length > 0) {
        setError(t.chatKnowledgeImportFailed.replace('{n}', String(failures.length)) + failures.join('; '))
      }
    },
    [refreshDocs, refreshLibraries, t],
  )

  const handleUpload = async () => {
    if (!selectedId) return
    let picked: string | string[] | null
    try {
      picked = await open({ multiple: true, filters: [{ name: 'Documents', extensions: UPLOAD_EXTS }] })
    } catch (e) {
      setError(String(e))
      return
    }
    if (!picked) return
    await uploadPaths(selectedId, Array.isArray(picked) ? picked : [picked])
  }

  // 拖拽导入：Tauri drag-drop 事件才带真实文件路径；窗口级事件，本页挂载期间全窗口接收
  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    let unlisten: (() => void) | undefined

    getCurrentWebview()
      .onDragDropEvent((event) => {
        if (cancelled) return
        const p = event.payload
        if (p.type === 'enter' || p.type === 'over') {
          setDragActive(Boolean(selectedRef.current))
          return
        }
        if (p.type === 'leave') {
          setDragActive(false)
          return
        }
        if (p.type === 'drop') {
          setDragActive(false)
          const kbId = selectedRef.current
          if (!kbId) return
          const paths = p.paths.filter((path) => {
            const ext = path.split('.').pop()?.toLowerCase() ?? ''
            return UPLOAD_EXTS.includes(ext)
          })
          if (paths.length === 0) {
            setError(t.chatKnowledgeDropUnsupported)
            return
          }
          void uploadPaths(kbId, paths)
        }
      })
      .then((fn) => {
        if (cancelled) fn()
        else unlisten = fn
      })
      .catch((err) => console.error('KB drag-drop listen failed:', err))

    return () => {
      cancelled = true
      setDragActive(false)
      unlisten?.()
    }
  }, [uploadPaths, t])

  const handleImportUrl = async (doc?: KnowledgeDocument) => {
    if (!selectedId) return
    const url = doc?.sourceUrl ?? urlInput.trim()
    if (!url) return
    setBusy(true)
    setError(null)
    try {
      await kbImportUrl(selectedId, url, doc?.id)
      if (!doc) setUrlInput('')
      await refreshDocs(selectedId).catch(() => {})
      await refreshLibraries()
    } catch (e) {
      setError(t.chatKnowledgeUrlImportFailed + String(e))
    } finally {
      setBusy(false)
    }
  }

  const handleDeleteLibrary = async (kbId: string) => {
    if (!(await confirmDialog({ message: t.chatKnowledgeDeleteLibraryConfirm, confirmLabel: t.dialogDelete, danger: true }))) return
    try {
      await kbDeleteLibrary(kbId)
      if (selectedId === kbId) setSelectedId(null)
      await refreshLibraries()
    } catch (e) {
      setError(String(e))
    }
  }

  const handleDeleteDoc = async (docId: string) => {
    if (!selectedId) return
    try {
      await kbDeleteDocument(selectedId, docId)
      await refreshDocs(selectedId)
      await refreshLibraries()
    } catch (e) {
      setError(String(e))
    }
  }

  const handleRename = async (kbId: string, name: string) => {
    const trimmed = name.trim()
    const current = libraries.find((l) => l.id === kbId)?.name
    if (!trimmed || trimmed === current) {
      setRenaming(false)
      return
    }
    try {
      await kbRenameLibrary(kbId, trimmed)
      setRenaming(false)
      await refreshLibraries()
    } catch (e) {
      setError(String(e))
    }
  }

  const handleChangeEmbedding = async (providerId: string, model: string) => {
    if (!selected || !providerId || !model) return
    if (providerId === selected.embeddingProviderId && model === selected.embeddingModel) return
    if (!(await confirmDialog({ message: t.chatKnowledgeChangeEmbeddingConfirm, confirmLabel: t.dialogConfirm, danger: true }))) return
    setBusy(true)
    try {
      await kbUpdateEmbedding(selected.id, providerId, model)
      await refreshLibraries()
      await refreshDocs(selected.id)
    } catch (e) {
      setError(String(e))
    } finally {
      setBusy(false)
    }
  }

  const handleReindex = async (docId?: string) => {
    if (!selected) return
    if (!docId && !(await confirmDialog({ message: t.chatKnowledgeReindexConfirm, confirmLabel: t.dialogConfirm, danger: true }))) return
    setBusy(true)
    try {
      await kbReindexLibrary(selected.id, docId)
      await refreshDocs(selected.id)
      await refreshLibraries()
    } catch (e) {
      setError(String(e))
    } finally {
      setBusy(false)
    }
  }

  return (
    <section className="kv kv-ext-page assistant-center-root">
      <header className="kv-ext-header">
        <div className="kv-ext-inner">
          <div className="kv-ext-heading">
            <div className="kv-ext-heading-title" data-tauri-drag-region="false">
              <h1>{t.contextSegmentKnowledgeBase}</h1>
              <div className="kv-plugin-segments" role="tablist" aria-label={t.contextSegmentKnowledgeBase}>
                {([
                  ['libraries', t.contextSegmentKnowledgeBase, libraries.length],
                  ['test', t.chatKnowledgeTabTest, null],
                  ['rag', `RAG ${t.settings}`, null],
                ] as const).map(([id, label, count]) => (
                  <button
                    key={id}
                    type="button"
                    role="tab"
                    className="kv-plugin-segment"
                    aria-selected={view === id}
                    aria-current={view === id ? 'page' : undefined}
                    onClick={() => setView(id)}
                  >
                    {label}
                    {count !== null && <span className="kv-plugin-segment-count">{count}</span>}
                  </button>
                ))}
              </div>
            </div>
            <div className="kv-ext-actions" data-tauri-drag-region="false">
              <IconButton size="md" variant="ghost" label={t.dockRefresh} onClick={() => void refreshLibraries()}>
                <RefreshCw size={15} />
              </IconButton>
              {view === 'libraries' && !selected && (
                <Button variant="primary" onClick={() => setCreating(true)}>
                  <Plus size={14} strokeWidth={1.75} />
                  {t.chatKnowledgeNewLibrary}
                </Button>
              )}
            </div>
          </div>
        </div>
      </header>

      <main className="kv-ext-scroll custom-scrollbar">
        <div className="kv-ext-inner">
          <ErrorNotice message={error} />

          {view === 'rag' ? (
            /* RAG 设置：复用 settings 的合并面板。 */
            <div key="rag" className="kv chat-motion-tab-in !bg-transparent">
              <KnowledgeRagPanel
                providers={providers}
                lang={lang}
                docProcessing={settings?.documentProcessing}
                onChangeDocProcessing={(dp: DocumentProcessingConfig) => persistSettingsPatch({ documentProcessing: dp })}
                kbConfig={settings?.knowledgeBase}
                onChangeKbConfig={(kb: KnowledgeBaseConfig) => persistSettingsPatch({ knowledgeBase: kb })}
                ragEnabled={ragEnabled}
                onToggleRag={toggleRag}
              />
            </div>
          ) : view === 'test' ? (
            <RetrievalTestPanel libraries={libraries} />
          ) : selected ? (
            /* ===== 库详情 ===== */
            <div key={selected.id} className="chat-motion-tab-in space-y-4">
              <div className="kv-ext-subbar">
                <div className="kv-ext-subbar-left">
                  <IconButton size="md" variant="ghost" label={t.chatKnowledgeAllLibraries} onClick={() => setSelectedId(null)}>
                    <ArrowLeft size={16} />
                  </IconButton>
                  <div className="min-w-0 flex-1">
                    {renaming ? (
                      <div className="flex flex-wrap items-center gap-2">
                        <Input value={renameDraft} onChange={setRenameDraft} className="w-56" placeholder={t.chatKnowledgeNamePlaceholder} />
                        <Button size="sm" variant="primary" disabled={busy || !renameDraft.trim()} onClick={() => void handleRename(selected.id, renameDraft)}>
                          {t.save}
                        </Button>
                        <Button size="sm" variant="ghost" onClick={() => setRenaming(false)}>
                          {t.cancel}
                        </Button>
                      </div>
                    ) : (
                      <div className="flex flex-wrap items-center gap-2">
                        <h2 className="m-0 truncate text-[18px] font-semibold text-[var(--text)]">{selected.name}</h2>
                        <span className="kv-ext-pill">{t.chatKnowledgeStatsDocs.replace('{n}', String(selected.docCount))}</span>
                        <span className="kv-ext-pill">{t.chatKnowledgeChunks.replace('{n}', String(selected.chunkCount))}</span>
                        {selected.embeddingDim > 0 && (
                          <span className="kv-ext-pill">{t.chatKnowledgeDimensions.replace('{n}', String(selected.embeddingDim))}</span>
                        )}
                      </div>
                    )}
                  </div>
                </div>
                {!renaming && (
                  <div className="kv-ext-subbar-actions" data-tauri-drag-region="false">
                    <IconButton
                      size="sm"
                      variant="ghost"
                      label={t.chatRename}
                      onClick={() => {
                        setRenaming(true)
                        setRenameDraft(selected.name)
                      }}
                    >
                      <Pencil size={14} />
                    </IconButton>
                    <IconButton size="sm" variant="danger" label={t.chatKnowledgeDeleteLibrary} onClick={() => void handleDeleteLibrary(selected.id)}>
                      <Trash2 size={14} />
                    </IconButton>
                  </div>
                )}
              </div>

              {/* Embedding 模型 */}
              <section className="kv-ext-panel">
                <h3 className="kv-ext-panel-title">{t.chatKnowledgeEmbeddingModelSection}</h3>
                <div className="space-y-3.5">
                  <EmbeddingModelPicker
                    providers={providers}
                    providerId={editProviderId}
                    model={editModel}
                    onChange={(p, m) => {
                      setEditProviderId(p)
                      setEditModel(m)
                    }}
                  />
                  {(editProviderId !== selected.embeddingProviderId || editModel !== selected.embeddingModel) && (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={busy || !editProviderId || !editModel}
                      onClick={() => void handleChangeEmbedding(editProviderId, editModel)}
                    >
                      {t.chatKnowledgeApplyAndRebuild}
                    </Button>
                  )}

                  <div className="border-t border-[var(--theme-surface-border)] pt-3.5">
                    <div className="flex items-center justify-between gap-3">
                      <span className="text-[12.5px] font-medium text-[var(--text)]">{t.chatKnowledgeRequestChunks}</span>
                      <span className="kv-ext-pill font-mono">{batchDraft}</span>
                    </div>
                    <input
                      type="range"
                      min={EMBED_BATCH_MIN}
                      max={EMBED_BATCH_MAX}
                      step={1}
                      value={batchDraft}
                      onChange={(e) => setBatchDraft(Number(e.target.value))}
                      onPointerUp={() => void commitBatchSize(selected.id, batchDraft)}
                      onBlur={() => void commitBatchSize(selected.id, batchDraft)}
                      className="mt-2 w-full"
                      style={{ accentColor: 'var(--accent)' }}
                      data-tauri-drag-region="false"
                    />
                    <div className="flex justify-between text-[11px] text-[var(--text-faint)]">
                      <span>{EMBED_BATCH_MIN}</span>
                      <span>{EMBED_BATCH_MAX}</span>
                    </div>
                    <p className="m-0 mt-1.5 text-xs leading-relaxed text-[var(--text-muted)]">
                      {t.chatKnowledgeBatchHint.replace('{n}', String(EMBED_BATCH_DEFAULT))}
                    </p>
                  </div>
                </div>
              </section>

              {/* 文档 */}
              <section className="kv-ext-panel">
                <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
                  <h3 className="kv-ext-panel-title !mb-0">{t.chatKnowledgeDocsSection}</h3>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button size="sm" variant="ghost" disabled={busy || docs.length === 0} onClick={() => void handleReindex()}>
                      <RefreshCw size={13} /> {t.chatKnowledgeReindex}
                    </Button>
                    <Button size="sm" variant="primary" disabled={busy} onClick={() => void handleUpload()}>
                      <Upload size={13} /> {t.chatKnowledgeImportDocs}
                    </Button>
                  </div>
                </div>
                <div className="space-y-3">
                  <p className="m-0 text-xs text-[var(--text-muted)]">
                    {lang === 'zh' ? '索引保存在本机。' : 'The index is stored locally. '}
                    {embedder && (lang === 'zh'
                      ? `文本片段会发给本库的嵌入服务 ${embedder.name || embedder.id}。`
                      : `Text excerpts are sent to this library’s embedding service, ${embedder.name || embedder.id}. `)}
                    {parser && (lang === 'zh'
                      ? `使用 ${parser.name || parser.id} 解析时，文档会发给该服务。`
                      : `When ${parser.name || parser.id} handles parsing, it receives the document.`)}
                  </p>

                  <div className="flex flex-wrap items-center gap-2">
                    <div className="relative min-w-[220px] flex-1">
                      <Link2 size={14} className="pointer-events-none absolute left-3 top-1/2 z-10 -translate-y-1/2 text-[var(--text-faint)]" />
                      <Input className="!pl-9" value={urlInput} onChange={setUrlInput} placeholder={t.chatKnowledgeUrlPlaceholder} mono />
                    </div>
                    <Button disabled={busy || !urlInput.trim()} onClick={() => void handleImportUrl()}>
                      <Plus size={14} /> {t.chatKnowledgeImportUrl}
                    </Button>
                  </div>

                  {/* 拖拽 / 点击上传区 */}
                  <button
                    type="button"
                    disabled={busy}
                    onClick={() => void handleUpload()}
                    data-tauri-drag-region="false"
                    className={`flex w-full flex-col items-center gap-2 rounded-xl border border-dashed px-4 py-7 text-center transition-colors duration-[var(--kv-dur-fast)] disabled:opacity-50 ${
                      dragActive
                        ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
                        : 'border-[var(--theme-surface-border-strong)] bg-[var(--theme-surface-soft)] hover:border-[var(--accent)]'
                    }`}
                  >
                    <Upload size={19} className={dragActive ? 'text-[var(--accent)]' : 'text-[var(--text-muted)]'} />
                    <span className={`text-[13px] font-medium ${dragActive ? 'text-[var(--accent)]' : 'text-[var(--text)]'}`}>
                      {dragActive ? t.chatKnowledgeDropRelease : t.chatKnowledgeClickToImport}
                    </span>
                    <span className="max-w-md text-xs leading-relaxed text-[var(--text-muted)]">
                      {t.chatKnowledgeDropHint}
                    </span>
                  </button>

                  {docs.length > 0 && (
                    <div className="divide-y divide-[var(--theme-surface-border)] overflow-hidden rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)]">
                      {docs.map((doc) => (
                        <DocRow
                          key={doc.id}
                          doc={doc}
                          progress={progress[doc.id]}
                          onDelete={() => void handleDeleteDoc(doc.id)}
                          onRetry={() => void handleReindex(doc.id)}
                          onRefresh={doc.sourceUrl ? () => void handleImportUrl(doc) : undefined}
                          busy={busy}
                        />
                      ))}
                    </div>
                  )}
                </div>
              </section>
            </div>
          ) : (
            /* ===== 库列表 ===== */
            <div key="libraries" className="chat-motion-tab-in space-y-4">
              {creating && (
                <div className="kv-ext-panel kv-ext-panel--soft chat-motion-search-reveal">
                  <h3 className="kv-ext-panel-title">{t.chatKnowledgeNewLibrary}</h3>
                  <div className="flex flex-wrap items-center gap-2">
                    <Input value={newName} onChange={setNewName} placeholder={t.chatKnowledgeNamePlaceholder} className="w-48" />
                    <EmbeddingModelPicker
                      providers={providers}
                      providerId={newProviderId}
                      model={newModel}
                      onChange={(p, m) => {
                        setNewProviderId(p)
                        setNewModel(m)
                      }}
                      showBadges={false}
                    />
                    <Button variant="primary" disabled={busy} onClick={() => void handleCreate()}>
                      <Plus size={14} /> {t.chatKnowledgeCreate}
                    </Button>
                    <Button variant="ghost" onClick={() => setCreating(false)}>
                      {t.cancel}
                    </Button>
                  </div>
                  <p className="m-0 mt-2.5 text-xs text-[var(--text-muted)]">
                    {t.chatKnowledgeCreateHint}
                  </p>
                </div>
              )}

              {loading ? (
                <div className="kv-ext-grid">
                  {Array.from({ length: 3 }, (_, i) => (
                    <div key={i} className="kv-ext-panel">
                      <div className="kv-skeleton size-9 rounded-lg" />
                      <div className="kv-skeleton mt-3 h-4 w-2/5 rounded" />
                      <div className="kv-skeleton mt-2 h-3 w-3/4 rounded" />
                    </div>
                  ))}
                </div>
              ) : libraries.length === 0 && !creating ? (
                <div className="kv-ext-empty chat-motion-fade-up">
                  <span className="kv-ext-empty-icon" aria-hidden="true">
                    <Library size={22} strokeWidth={1.6} />
                  </span>
                  <h2>{t.chatKnowledgeEmptyTitle}</h2>
                  <p>{t.chatKnowledgeEmptyHint}</p>
                  <div className="kv-ext-empty-actions" data-tauri-drag-region="false">
                    <Button variant="primary" onClick={() => setCreating(true)}>
                      <Plus size={14} strokeWidth={1.75} />
                      {t.chatKnowledgeNewLibrary}
                    </Button>
                  </div>
                </div>
              ) : (
                <div className="kv-ext-grid">
                  {libraries.map((lib, index) => (
                    <LibraryCard key={lib.id} lib={lib} index={index} onOpen={() => setSelectedId(lib.id)} />
                  ))}
                  {!creating && (
                    <button
                      type="button"
                      onClick={() => setCreating(true)}
                      data-tauri-drag-region="false"
                      style={{ '--chat-motion-delay': `${Math.min(libraries.length, 8) * 20}ms` } as CSSProperties}
                      className="kv-ext-card-add chat-motion-fade-up"
                    >
                      <Plus size={20} />
                      <span>{t.chatKnowledgeNewLibrary}</span>
                    </button>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
      </main>
    </section>
  )
}
