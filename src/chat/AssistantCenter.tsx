import { ErrorNotice } from '../components/AppNotice'
import { useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react'
import {
  ArrowLeft,
  BookOpen,
  Check,
  Copy,
  Minus,
  Pencil,
  Play,
  Plus,
  RefreshCw,
  Save,
  Sparkles,
  Trash2,
  Wrench,
} from 'lucide-react'
import { api, type ModelProvider } from '../api/tauri'
import { getSettingsCached } from '../api/settingsCache'
import { Button, IconButton } from '../components/Button'
import { isProviderEnabled } from '../settings/public/providers'
import { Checkbox, Input, SearchInput, Select, TextArea } from '../settings/public/controls'
import { useLang, useT } from '../components/i18n'
import { AgentIcon } from '../settings/public/icons'
import { chatApi } from './api'
import { AssistantAvatar } from './AssistantAvatar'
import { kbListLibraries, type KnowledgeLibrary } from './knowledgeBase'
import type { ChatAssistant, SkillMeta } from './types'
import { confirmDialog } from '../components/dialogQueue'
import { useWindowStore } from '../utils/windowStore'
import {
  abandonAssistantEdit,
  assistantDraftStore,
  assistantSaveLanded,
  beginAssistantEdit,
  blockAssistantSave,
  forgetAssistantLanding,
  joinAssistantSave,
  saveAssistantDraft,
  updateAssistantDraft,
} from './assistantDraftStore'
import './market/market.css'
import './centerPages.css'

interface AssistantCenterProps {
  skills: SkillMeta[]
  currentAssistantId?: string | null
  onStartAssistantChat: (assistant: ChatAssistant) => void
  onStartBuilder?: () => void
  onApplyAssistant?: (assistantId: string | null) => void
}

type AssistantDraft = ChatAssistant
type CenterView = 'list' | 'detail' | 'edit'
type SuiteTab = 'installed' | 'all'

const assistantColors = ['#6A8FBD', '#2f6ff0', '#4F9D7A', '#8A6FBD', '#B7791F', '#5E8C6A']

function nowSeconds() {
  return Math.floor(Date.now() / 1000)
}

function listFromMaybe<T>(snake?: T[], camel?: T[]): T[] {
  return Array.isArray(snake) ? snake : Array.isArray(camel) ? camel : []
}

function assistantMcpIds(assistant?: ChatAssistant | null): string[] {
  return listFromMaybe(assistant?.mcp_server_ids, assistant?.mcpServerIds)
}

function assistantSkillIds(assistant?: ChatAssistant | null): string[] {
  return listFromMaybe(assistant?.skill_ids, assistant?.skillIds)
}

function toggleId(list: string[], id: string): string[] {
  return list.includes(id) ? list.filter((item) => item !== id) : [...list, id]
}

function createBlankAssistant(): AssistantDraft {
  const now = nowSeconds()
  return {
    id: `asst_${crypto.randomUUID()}`,
    name: '新助手',
    description: '',
    icon: 'bot',
    color: '#6A8FBD',
    source: 'user',
    system_prompt: '',
    provider_id: '',
    model: '',
    tool_policy: 'preferences',
    mcp_server_ids: [],
    skill_ids: [],
    knowledge_base_ids: [],
    enabled: true,
    installed: true,
    archived: false,
    built_in: false,
    created_at: now,
    updated_at: now,
  }
}

function assistantMatches(assistant: ChatAssistant, query: string) {
  if (!query) return true
  const text = [assistant.name, assistant.description, assistant.system_prompt ?? assistant.systemPrompt]
    .filter(Boolean)
    .join('\n')
    .toLowerCase()
  return text.includes(query)
}

function providerModels(provider?: ModelProvider): string[] {
  if (!provider) return []
  return provider.enabledModels.length > 0 ? provider.enabledModels : provider.availableModels
}

function suiteStats(assistant: ChatAssistant) {
  return {
    mcp: assistantMcpIds(assistant).length,
    skills: assistantSkillIds(assistant).length,
  }
}

function AssistantSuiteCard({
  assistant,
  index,
  onOpen,
  onStartChat,
  onToggleInstalled,
}: {
  assistant: ChatAssistant
  index: number
  onOpen: (assistant: ChatAssistant) => void
  onStartChat: (assistant: ChatAssistant) => void
  onToggleInstalled: (assistant: ChatAssistant) => void
}) {
  const t = useT()
  const stats = suiteStats(assistant)
  const builtIn = assistant.built_in ?? assistant.builtIn ?? false
  const inFavorites = (assistant.installed ?? true) !== false

  return (
    <article
      role="button"
      tabIndex={0}
      onClick={() => onOpen(assistant)}
      onKeyDown={(event) => {
        if (event.key === 'Enter' || event.key === ' ') {
          event.preventDefault()
          onOpen(assistant)
        }
      }}
      data-tauri-drag-region="false"
      aria-label={t.chatAssistantOpenNamed.replace('{name}', assistant.name)}
      style={{ '--chat-motion-delay': `${Math.min(index, 8) * 20}ms` } as CSSProperties}
      className="kv-ext-card chat-motion-fade-up group"
    >
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2.5">
          <AssistantAvatar assistant={assistant} size="card" />
          <span className="truncate text-[14px] font-semibold leading-tight text-[var(--text)]">
            {assistant.name}
          </span>
        </div>
        {!builtIn && (
          <span className="kv-ext-pill shrink-0">
            {t.chatAssistantCustom}
          </span>
        )}
      </div>
      <p className="mt-2 line-clamp-2 min-h-[2.6em] flex-1 text-[12.5px] leading-[1.5] text-[var(--text-muted)]">
        {assistant.description || t.chatAssistantNoDescription}
      </p>
      <div className="kv-ext-card-foot">
        <div className="flex min-w-0 items-center gap-1.5 text-[11.5px] tabular-nums text-[var(--text-faint)]">
          <span className="shrink-0">{stats.mcp} MCP</span>
          <span className="shrink-0 opacity-50">·</span>
          <span className="shrink-0">{t.chatAssistantSkillCount.replace('{n}', String(stats.skills))}</span>
        </div>
        <div
          className="flex shrink-0 items-center gap-1"
          onClick={(event) => event.stopPropagation()}
          onKeyDown={(event) => event.stopPropagation()}
        >
          {inFavorites ? (
            <>
              <IconButton
                size="sm"
                variant="ghost"
                onClick={() => onStartChat(assistant)}
                label={t.chatAssistantStartChatNamed.replace('{name}', assistant.name)}
                title={t.chatAssistantStartChat}
              >
                <Play size={14} />
              </IconButton>
              <IconButton
                size="sm"
                variant="ghost"
                onClick={() => onToggleInstalled(assistant)}
                label={t.chatAssistantRemoveFromFavoritesNamed.replace('{name}', assistant.name)}
                title={t.chatAssistantRemoveFromFavorites}
              >
                <Minus size={14} />
              </IconButton>
            </>
          ) : (
            <Button
              size="sm"
              onClick={() => onToggleInstalled(assistant)}
              title={t.chatAssistantAddToFavorites}
            >
              {t.chatAssistantAdd}
            </Button>
          )}
        </div>
      </div>
    </article>
  )
}

export function AssistantCenter({
  skills,
  currentAssistantId,
  onStartAssistantChat,
  onStartBuilder,
  onApplyAssistant,
}: AssistantCenterProps) {
  const t = useT()
  const lang = useLang()
  const [session] = useWindowStore(assistantDraftStore)
  const [assistants, setAssistants] = useState<ChatAssistant[]>([])
  const [libraries, setLibraries] = useState<KnowledgeLibrary[]>([])
  const [providers, setProviders] = useState<ModelProvider[]>([])
  const [mcpServers, setMcpServers] = useState<Array<{ id: string; name: string }>>([])
  const [selectedId, setSelectedId] = useState<string | null>(
    () => assistantDraftStore.getSnapshot().draft?.id ?? currentAssistantId ?? null,
  )
  const [query, setQuery] = useState('')
  const [localView, setView] = useState<CenterView>('list')
  const [tab, setTab] = useState<SuiteTab>('installed')
  const [loading, setLoading] = useState(false)
  const [working, setWorking] = useState(false)
  const [error, setError] = useState('')
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])
  const navigation = useRef({ selectedId, localView })
  navigation.current = { selectedId, localView }
  const draft = session.draft
  const saving = session.status === 'saving' || working
  const view: CenterView = session.editing ? 'edit' : localView === 'edit' ? 'list' : localView
  const bannerError = (session.editing ? session.error : '') || error

  const loadAssistants = useCallback(async (preferredId?: string | null) => {
    setLoading(true)
    setError('')
    try {
      const data = await chatApi.getAssistants()
      setAssistants(data)
      const open = assistantDraftStore.getSnapshot()
      if (open.editing && open.draft) {
        setSelectedId(open.draft.id)
        return
      }
      const nextSelectedId = preferredId ?? currentAssistantId ?? data[0]?.id ?? null
      const selected = data.find((assistant) => assistant.id === nextSelectedId) ?? null
      setSelectedId(selected?.id ?? null)
    } catch (err) {
      setError(typeof err === 'string' ? err : (err as Error).message || t.chatAssistantLoadFailed)
    } finally {
      setLoading(false)
    }
  }, [currentAssistantId, t])

  const loadProviders = useCallback(async () => {
    try {
      const settings = await getSettingsCached()
      setProviders(settings.providers || [])
      setMcpServers(
        (settings.chatTools?.servers ?? []).map((server) => ({ id: server.id, name: server.name })),
      )
    } catch {
      setProviders([])
      setMcpServers([])
    }
  }, [])

  useEffect(() => {
    void loadAssistants(currentAssistantId)
    void loadProviders()
  }, [currentAssistantId, loadAssistants, loadProviders])

  // 对话搭建落库后会发 chat-assistants-changed,刷新列表让新专家实时出现。
  useEffect(() => {
    const unlistenPromise = api.onChatAssistantsChanged(() => void loadAssistants())
    return () => {
      void unlistenPromise.then((unlisten) => unlisten())
    }
  }, [loadAssistants])

  useEffect(() => {
    if (view === 'list') return
    let active = true
    void kbListLibraries().then((items) => {
      if (active) setLibraries(items)
    }).catch((err: unknown) => {
      if (active) setError(String(err))
    })
    return () => { active = false }
  }, [view])

  const selectedAssistant = useMemo(
    () => assistants.find((assistant) => assistant.id === selectedId) ?? null,
    [assistants, selectedId],
  )

  const filteredAssistants = useMemo(() => {
    const normalizedQuery = query.trim().toLowerCase()
    return assistants.filter((assistant) => {
      if (!assistantMatches(assistant, normalizedQuery)) return false
      if (tab === 'installed' && assistant.installed === false) return false
      return true
    })
  }, [assistants, query, tab])

  const enabledProviders = useMemo(
    () => providers.filter(isProviderEnabled),
    [providers],
  )

  const selectedProvider = providers.find((provider) => provider.id === (draft?.provider_id ?? draft?.providerId))
  const models = providerModels(selectedProvider)
  const draftMcpIds = assistantMcpIds(draft)
  const draftSkillIds = assistantSkillIds(draft)
  const draftLibraryIds = draft?.knowledge_base_ids ?? draft?.knowledgeBaseIds ?? []
  const canApplyCurrent = Boolean(onApplyAssistant)
  const installedCount = assistants.filter((assistant) => assistant.installed !== false).length

  const updateDraft = <K extends keyof AssistantDraft>(key: K, value: AssistantDraft[K]) => {
    updateAssistantDraft((prev) => ({ ...prev, [key]: value }))
  }

  const openDetail = (assistant: ChatAssistant) => {
    setSelectedId(assistant.id)
    setView('detail')
    setError('')
  }

  const handleCreate = () => {
    const blank = createBlankAssistant()
    beginAssistantEdit(blank, false)
    setSelectedId(blank.id)
    setError('')
  }

  const leaveEditIfSettled = (saved: ChatAssistant | null, editingSession: number) => {
    if (!saved || !mounted.current) return false
    const snap = assistantDraftStore.getSnapshot()
    if (snap.session !== editingSession || snap.draft?.id !== saved.id || !snap.editing || snap.status === 'error' || snap.revision !== snap.acknowledgedRevision) return false
    abandonAssistantEdit()
    setSelectedId(saved.id)
    return true
  }

  const saveDraft = async (): Promise<ChatAssistant | null> => {
    const editingSession = assistantDraftStore.getSnapshot().session
    const saved = await saveAssistantDraft(t.chatAssistantNameRequired)
    if (!saved || !mounted.current || assistantDraftStore.getSnapshot().session !== editingSession) return null
    if (assistantDraftStore.getSnapshot().editing) await loadAssistants(saved.id)
    const snap = assistantDraftStore.getSnapshot()
    if (!mounted.current || snap.session !== editingSession || snap.status === 'error' || (snap.editing && snap.revision !== snap.acknowledgedRevision)) return null
    return saved
  }

  const handleDuplicate = async (assistant?: ChatAssistant | null) => {
    const target = assistant ?? draft
    if (!target || !assistants.some((item) => item.id === target.id)) return
    const editingSession = assistantDraftStore.getSnapshot().session
    const originSelectedId = navigation.current.selectedId
    const originView = navigation.current.localView
    const navigationHeld = () => {
      const place = navigation.current
      return mounted.current
        && assistantDraftStore.getSnapshot().session === editingSession
        && place.selectedId === originSelectedId
        && place.localView === originView
    }
    setWorking(true)
    setError('')
    try {
      const copy = await chatApi.duplicateAssistant(target.id)
      if (!mounted.current) return
      const data = await chatApi.getAssistants()
      if (!mounted.current) return
      setAssistants(data)
      if (!navigationHeld()) return
      setSelectedId(copy.id)
      beginAssistantEdit(copy, true)
    } catch (err) {
      if (!mounted.current) return
      setError(typeof err === 'string' ? err : (err as Error).message || t.chatAssistantDuplicateFailed)
    } finally {
      if (mounted.current) setWorking(false)
    }
  }

  const handleDelete = async () => {
    const current = assistantDraftStore.getSnapshot().draft
    if (!current) return
    const capturedId = current.id
    const editingSession = assistantDraftStore.getSnapshot().session
    const ownsEdit = () => {
      if (!mounted.current) return false
      const snap = assistantDraftStore.getSnapshot()
      return snap.editing && snap.session === editingSession && snap.draft?.id === capturedId
    }
    const exists = assistants.some((assistant) => assistant.id === capturedId) || assistantSaveLanded(capturedId)
    if (!exists) {
      const release = blockAssistantSave(capturedId)
      try {
        await joinAssistantSave(capturedId)
        if (assistantSaveLanded(capturedId)) {
          await chatApi.deleteAssistant(capturedId)
          forgetAssistantLanding(capturedId)
        }
        if (!ownsEdit()) return
        abandonAssistantEdit()
        setSelectedId(null)
        setView('list')
      } catch (err) {
        if (!mounted.current) return
        setError(typeof err === 'string' ? err : (err as Error).message || t.chatAssistantDeleteFailed)
      } finally {
        release()
      }
      return
    }
    if (!(await confirmDialog({ message: t.chatAssistantDeleteConfirm.replace('{name}', () => current.name), confirmLabel: t.dialogDelete, danger: true }))) return
    const release = blockAssistantSave(capturedId)
    try {
      if (mounted.current) setError('')
      await joinAssistantSave(capturedId)
      await chatApi.deleteAssistant(capturedId)
      forgetAssistantLanding(capturedId)
      if (!mounted.current) return
      if (!ownsEdit()) {
        const data = await chatApi.getAssistants()
        if (!mounted.current) return
        setAssistants(data)
        return
      }
      abandonAssistantEdit()
      const leftSession = assistantDraftStore.getSnapshot().session
      await loadAssistants(null)
      if (!mounted.current || assistantDraftStore.getSnapshot().session !== leftSession) return
      setView('list')
    } catch (err) {
      if (!mounted.current) return
      setError(typeof err === 'string' ? err : (err as Error).message || t.chatAssistantDeleteFailed)
    } finally {
      release()
    }
  }

  const handleStartChat = async (assistant?: ChatAssistant | null) => {
    if (assistant) {
      onStartAssistantChat(assistant)
      return
    }
    const editingSession = assistantDraftStore.getSnapshot().session
    const saved = await saveDraft()
    if (saved && leaveEditIfSettled(saved, editingSession)) onStartAssistantChat(saved)
  }

  const handleApplyAssistant = async (assistant?: ChatAssistant | null) => {
    const target = assistant ?? await saveDraft()
    if (target) onApplyAssistant?.(target.id)
  }

  // 常用（收藏夹）：切换专家是否「加入常用」。加入后才在对话栏的专家选择器里可选、可调用。
  const handleToggleInstalled = async (assistant: ChatAssistant) => {
    const next = (assistant.installed ?? true) === false
    try {
      await chatApi.updateAssistant({ ...assistant, installed: next })
      await loadAssistants(assistant.id)
    } catch (err) {
      setError(typeof err === 'string' ? err : (err as Error).message || t.chatOperationFailed)
    }
  }

  const renderList = () => (
    <>
      <header className="kv-ext-header">
        <div className="kv-ext-inner">
          <div className="kv-ext-heading">
            <div className="kv-ext-heading-title" data-tauri-drag-region="false">
              <h1>{t.chatAssistantTitle}</h1>
              <div className="kv-plugin-segments" role="tablist" aria-label={t.chatAssistantTitle}>
                {([
                  ['installed', t.chatAssistantTabInstalled, installedCount],
                  ['all', t.chatAssistantTabAll, assistants.length],
                ] as const).map(([value, label, count]) => (
                  <button
                    key={value}
                    type="button"
                    role="tab"
                    className="kv-plugin-segment"
                    aria-selected={tab === value}
                    aria-current={tab === value ? 'page' : undefined}
                    onClick={() => setTab(value)}
                  >
                    {label}
                    <span className="kv-plugin-segment-count">{count}</span>
                  </button>
                ))}
              </div>
            </div>
            <div className="kv-ext-actions" data-tauri-drag-region="false">
              <SearchInput
                className="w-[200px]"
                value={query}
                onChange={setQuery}
                placeholder={t.chatAssistantSearch}
                aria-label={t.chatAssistantSearch}
                clearLabel={t.dialogClear}
              />
              <IconButton
                size="md"
                variant="ghost"
                onClick={() => void loadAssistants(selectedId)}
                label={t.chatAssistantRefresh}
                title={t.chatAssistantRefreshShort}
              >
                <RefreshCw size={15} className={loading ? 'animate-spin' : undefined} />
              </IconButton>
              {onStartBuilder && (
                <Button onClick={() => onStartBuilder()} title={t.chatAssistantBuildViaChat}>
                  <Sparkles size={14} strokeWidth={1.75} />
                  {t.chatAssistantAiCreate}
                </Button>
              )}
              <Button variant="primary" onClick={handleCreate}>
                <Plus size={14} strokeWidth={1.75} />
                {t.chatAssistantCreate}
              </Button>
            </div>
          </div>
        </div>
      </header>

      <main className="kv-ext-scroll custom-scrollbar">
        <div className="kv-ext-inner">
          {bannerError && <ErrorNotice message={bannerError} />}
          {loading ? (
            <div className="kv-ext-grid">
              {Array.from({ length: 6 }, (_, i) => (
                <div key={i} className="kv-ext-panel">
                  <div className="kv-skeleton h-4 w-2/5 rounded" />
                  <div className="kv-skeleton mt-3 h-3 w-full rounded" />
                  <div className="kv-skeleton mt-1.5 h-3 w-3/4 rounded" />
                  <div className="kv-skeleton mt-4 h-7 w-full rounded" />
                </div>
              ))}
            </div>
          ) : filteredAssistants.length === 0 ? (
            <div className="kv-ext-empty chat-motion-fade-up">
              <span className="kv-ext-empty-icon" aria-hidden="true">
                <AgentIcon size={22} />
              </span>
              <h2>
                {tab === 'installed' && !query.trim()
                  ? (lang === 'zh' ? '还没有常用专家' : 'No favorite assistants yet')
                  : t.chatAssistantNoMatch}
              </h2>
              {tab === 'installed' && !query.trim() && (
                <p>{t.chatAssistantEmptyFavorites}</p>
              )}
              <div className="kv-ext-empty-actions" data-tauri-drag-region="false">
                {tab === 'installed' && !query.trim() && assistants.length > 0 && (
                  <Button variant="primary" onClick={() => setTab('all')}>
                    {t.chatAssistantTabAll}
                  </Button>
                )}
                {query.trim() ? (
                  <Button onClick={() => setQuery('')}>{t.dialogClear}</Button>
                ) : (
                  <Button variant={assistants.length === 0 ? 'primary' : 'default'} onClick={handleCreate}>
                    <Plus size={14} strokeWidth={1.75} />
                    {t.chatAssistantCreate}
                  </Button>
                )}
              </div>
            </div>
          ) : (
            <div key={tab} className="kv-ext-grid chat-motion-tab-in">
              {filteredAssistants.map((assistant, index) => (
                <AssistantSuiteCard
                  key={assistant.id}
                  assistant={assistant}
                  index={index}
                  onOpen={openDetail}
                  onStartChat={(item) => void handleStartChat(item)}
                  onToggleInstalled={(item) => void handleToggleInstalled(item)}
                />
              ))}
            </div>
          )}
        </div>
      </main>
    </>
  )

  const renderDetail = () => {
    const assistant = selectedAssistant
    if (!assistant) return renderList()
    const usedMcpIds = assistantMcpIds(assistant)
    const usedSkillIds = assistantSkillIds(assistant)
    const libraryIds = assistant.knowledge_base_ids ?? assistant.knowledgeBaseIds ?? []
    const mcpNames = usedMcpIds.map((id) => mcpServers.find((s) => s.id === id)?.name ?? id)
    const skillNames = usedSkillIds.map((id) => skills.find((s) => s.id === id)?.name ?? id)
    const systemPrompt = assistant.system_prompt ?? assistant.systemPrompt ?? ''
    return (
      <main className="kv-ext-scroll custom-scrollbar">
        <div className="kv-ext-inner pt-3">
          {bannerError && <ErrorNotice message={bannerError} />}
          <div className="kv-ext-subbar">
            <div className="kv-ext-subbar-left">
              <IconButton
                size="md"
                variant="ghost"
                onClick={() => setView('list')}
                label={t.chatAssistantBackToList}
              >
                <ArrowLeft size={16} />
              </IconButton>
              <AssistantAvatar assistant={assistant} size="card" />
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <h2 className="m-0 truncate text-[18px] font-semibold text-[var(--text)]">
                    {assistant.name}
                  </h2>
                  <span className="kv-ext-pill">
                    {(assistant.installed ?? true) === false ? t.chatAssistantNotInFavorites : t.chatAssistantInFavorites}
                  </span>
                </div>
              </div>
            </div>
            <div className="kv-ext-subbar-actions" data-tauri-drag-region="false">
              {(assistant.installed ?? true) === false ? (
                <Button onClick={() => void handleToggleInstalled(assistant)}>
                  <Plus size={14} />
                  {t.chatAssistantAddToFavorites}
                </Button>
              ) : (
                <Button variant="ghost" onClick={() => void handleToggleInstalled(assistant)}>
                  <Minus size={14} />
                  {t.chatAssistantRemoveFromFavorites}
                </Button>
              )}
              <Button
                onClick={() => {
                  beginAssistantEdit(assistant, true)
                  setSelectedId(assistant.id)
                }}
              >
                <Pencil size={14} />
                {t.chatAssistantEdit}
              </Button>
              <IconButton
                size="sm"
                variant="ghost"
                onClick={() => void handleDuplicate(assistant)}
                label={t.chatAssistantDuplicate}
              >
                <Copy size={14} />
              </IconButton>
              {canApplyCurrent && (
                <Button variant="ghost" onClick={() => void handleApplyAssistant(assistant)}>
                  <Check size={14} />
                  {t.chatAssistantApplyToChat}
                </Button>
              )}
              <Button variant="primary" onClick={() => void handleStartChat(assistant)}>
                <Play size={14} />
                {t.chatAssistantStartChat}
              </Button>
            </div>
          </div>

          <div className="space-y-4">
            <p className="m-0 text-[13.5px] leading-relaxed text-[var(--text-muted)]">
              {assistant.description || t.chatAssistantDetailNoDescription}
            </p>

            <section className="kv-ext-panel">
              <h3 className="kv-ext-panel-title">{t.chatSystemPrompt}</h3>
              <div className="whitespace-pre-wrap text-[13px] leading-relaxed text-[var(--text)]">
                {systemPrompt || <span className="text-[var(--text-muted)]">{t.chatAssistantNoSystemPrompt}</span>}
              </div>
            </section>

            <div className="grid gap-4 md:grid-cols-2">
              <section className="kv-ext-panel">
                <h3 className="kv-ext-panel-title flex items-center gap-2">
                  <Wrench size={14} className="text-[var(--text-muted)]" />
                  {assistant.tool_policy === 'allowlist' ? t.chatAssistantAllowedMcp : t.chatAssistantMcpServers}
                  <span className="kv-ext-pill">{mcpNames.length}</span>
                </h3>
                <div className="flex flex-wrap gap-1.5">
                  {mcpNames.length === 0 ? (
                    <span className="text-[12.5px] text-[var(--text-muted)]">{assistant.tool_policy === 'allowlist' ? t.chatAssistantNoneAllowedMcp : t.chatAssistantNoMcp}</span>
                  ) : mcpNames.map((name) => (
                    <span key={name} className="kv-ext-pill">{name}</span>
                  ))}
                </div>
              </section>

              <section className="kv-ext-panel">
                <h3 className="kv-ext-panel-title flex items-center gap-2">
                  <BookOpen size={14} className="text-[var(--text-muted)]" />
                  {assistant.tool_policy === 'allowlist' ? t.chatAssistantAllowedSkills : t.chatAssistantSkills}
                  <span className="kv-ext-pill">{skillNames.length}</span>
                </h3>
                <div className="flex flex-wrap gap-1.5">
                  {skillNames.length === 0 ? (
                    <span className="text-[12.5px] text-[var(--text-muted)]">{assistant.tool_policy === 'allowlist' ? t.chatAssistantNoneAllowedSkills : t.chatAssistantNoSkills}</span>
                  ) : skillNames.map((name) => (
                    <span key={name} className="kv-ext-pill">{name}</span>
                  ))}
                </div>
              </section>

              {libraryIds.length > 0 && (
                <section className="kv-ext-panel md:col-span-2">
                  <h3 className="kv-ext-panel-title">{t.chatAssistantKnowledgeBases}</h3>
                  <div className="flex flex-wrap gap-1.5">
                    {libraryIds.map((id) => (
                      <span key={id} className="kv-ext-pill">
                        {libraries.find((library) => library.id === id)?.name ?? id}
                      </span>
                    ))}
                  </div>
                </section>
              )}
            </div>
          </div>
        </div>
      </main>
    )
  }

  const renderEdit = () => {
    if (!draft) return renderList()
    return (
      <main className="kv-ext-scroll custom-scrollbar">
        <div className="kv-ext-inner pt-3">
          {bannerError && <ErrorNotice message={bannerError} />}
          <div className="kv-ext-subbar">
            <div className="kv-ext-subbar-left">
              <IconButton
                size="md"
                variant="ghost"
                onClick={() => {
                  abandonAssistantEdit()
                  setView(selectedAssistant ? 'detail' : 'list')
                }}
                label={t.chatAssistantBack}
              >
                <ArrowLeft size={16} />
              </IconButton>
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <h2 className="m-0 truncate text-[18px] font-semibold text-[var(--text)]">{t.chatAssistantEditTitle}</h2>
                  <span className="kv-ext-pill">
                    {draft.built_in ? t.chatAssistantBuiltinTemplate : t.chatAssistantCustomSuite}
                  </span>
                </div>
              </div>
            </div>
            <div className="kv-ext-subbar-actions" data-tauri-drag-region="false">
              <IconButton
                size="sm"
                variant="danger"
                onClick={() => void handleDelete()}
                disabled={working}
                label={t.chatAssistantDeleteTitle}
                title={t.chatDelete}
              >
                <Trash2 size={14} />
              </IconButton>
              <Button
                onClick={() => {
                  const editingSession = assistantDraftStore.getSnapshot().session
                  void saveDraft().then((saved) => {
                    if (leaveEditIfSettled(saved, editingSession)) setView('detail')
                  })
                }}
                disabled={saving}
              >
                <Save size={14} />
                {t.save}
              </Button>
              <Button variant="primary" onClick={() => void handleStartChat()} disabled={saving}>
                <Play size={14} />
                {t.chatAssistantStartChat}
              </Button>
            </div>
          </div>

          <div className="space-y-4">
            <section className="kv-ext-panel space-y-4">
              <div className="grid gap-3 sm:grid-cols-[7rem_minmax(0,1fr)]">
                <label className="block">
                  <span className="mb-1.5 block text-[12px] font-medium text-[var(--text-muted)]">{t.chatAssistantIcon}</span>
                  <Input value={draft.icon ?? ''} onChange={(value) => updateDraft('icon', value)} />
                </label>
                <label className="block">
                  <span className="mb-1.5 block text-[12px] font-medium text-[var(--text-muted)]">{t.chatAssistantName}</span>
                  <Input value={draft.name} onChange={(value) => updateDraft('name', value)} />
                </label>
              </div>
              <label className="block">
                <span className="mb-1.5 block text-[12px] font-medium text-[var(--text-muted)]">{t.chatAssistantDescription}</span>
                <Input value={draft.description ?? ''} onChange={(value) => updateDraft('description', value)} />
              </label>
              <label className="block">
                <span className="mb-1.5 block text-[12px] font-medium text-[var(--text-muted)]">{t.chatSystemPrompt}</span>
                <TextArea
                  value={draft.system_prompt ?? ''}
                  onChange={(value) => updateDraft('system_prompt', value)}
                  rows={7}
                />
              </label>
            </section>

            <section className="kv-ext-panel">
              <div className="grid gap-4 md:grid-cols-2">
                <div className="space-y-2">
                  <div className="flex items-center justify-between">
                    <span className="text-[12.5px] font-medium text-[var(--text)]">{draft.tool_policy === 'allowlist' ? t.chatAssistantAllowedMcp : t.chatAssistantMcpServers}</span>
                    <span className="text-[11px] text-[var(--text-faint)]">{t.chatAssistantSelectedCount.replace('{n}', String(draftMcpIds.length))}</span>
                  </div>
                  <div className="custom-scrollbar max-h-52 space-y-1 overflow-y-auto rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-2">
                    {mcpServers.length === 0 ? (
                      <div className="px-1.5 py-2 text-[12px] text-[var(--text-muted)]">{t.chatAssistantNoMcpConfigured}</div>
                    ) : mcpServers.map((server) => (
                      <Checkbox
                        key={server.id}
                        className="flex w-full rounded px-1.5 py-1.5 hover:bg-[var(--theme-surface-hover)]"
                        checked={draftMcpIds.includes(server.id)}
                        onChange={() => updateDraft('mcp_server_ids', toggleId(draftMcpIds, server.id))}
                      >
                        <span className="block truncate">{server.name}</span>
                      </Checkbox>
                    ))}
                  </div>
                </div>
                <div className="space-y-2">
                  <div className="flex items-center justify-between">
                    <span className="text-[12.5px] font-medium text-[var(--text)]">{draft.tool_policy === 'allowlist' ? t.chatAssistantAllowedSkills : t.chatAssistantSkills}</span>
                    <span className="text-[11px] text-[var(--text-faint)]">{t.chatAssistantSelectedCount.replace('{n}', String(draftSkillIds.length))}</span>
                  </div>
                  <div className="custom-scrollbar max-h-52 space-y-1 overflow-y-auto rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-2">
                    {skills.length === 0 ? (
                      <div className="px-1.5 py-2 text-[12px] text-[var(--text-muted)]">{t.chatAssistantNoAvailableSkills}</div>
                    ) : skills.map((skill) => (
                      <Checkbox
                        key={skill.id}
                        className="flex w-full rounded px-1.5 py-1.5 hover:bg-[var(--theme-surface-hover)]"
                        checked={draftSkillIds.includes(skill.id)}
                        onChange={() => updateDraft('skill_ids', toggleId(draftSkillIds, skill.id))}
                      >
                        <span className="block truncate">{skill.name}</span>
                      </Checkbox>
                    ))}
                  </div>
                </div>
                <div className="space-y-2 md:col-span-2">
                  <div className="text-[12.5px] font-medium text-[var(--text)]">{t.chatAssistantKnowledgeBases}</div>
                  <div className="custom-scrollbar max-h-48 space-y-1 overflow-y-auto rounded-lg border border-[var(--theme-surface-border)] bg-[var(--theme-surface-soft)] p-2">
                    {libraries.length === 0 && <div className="px-1.5 py-2 text-[12px] text-[var(--text-muted)]">{t.chatKnowledgeEmptyTitle}</div>}
                    {libraries.map((library) => (
                      <Checkbox
                        key={library.id}
                        className="flex w-full rounded px-1.5 py-1.5 hover:bg-[var(--theme-surface-hover)]"
                        checked={draftLibraryIds.includes(library.id)}
                        onChange={() => updateDraft('knowledge_base_ids', toggleId(draftLibraryIds, library.id))}
                      >
                        <span className="block truncate">{library.name}</span>
                      </Checkbox>
                    ))}
                  </div>
                </div>
              </div>
            </section>

            <div className="grid gap-4 lg:grid-cols-3">
              <section className="kv-ext-panel space-y-3">
                <div className="kv-ext-panel-title !mb-0">{t.chatAssistantRunSettings}</div>
                <label className="block">
                  <span className="mb-1 block text-[11.5px] text-[var(--text-muted)]">{t.chatAssistantModelProvider}</span>
                  <Select
                    value={draft.provider_id ?? ''}
                    onChange={(providerId) => {
                      const provider = providers.find((item) => item.id === providerId)
                      updateDraft('provider_id', providerId)
                      updateDraft('model', providerModels(provider)[0] ?? '')
                    }}
                    options={[
                      { value: '', label: t.chatAssistantFollowChatDefault },
                      ...enabledProviders.map((provider) => ({
                        value: provider.id,
                        label: provider.name,
                      })),
                    ]}
                  />
                </label>
                <label className="block">
                  <span className="mb-1 block text-[11.5px] text-[var(--text-muted)]">{t.sectionModel}</span>
                  <Select
                    value={draft.model ?? ''}
                    onChange={(model) => updateDraft('model', model)}
                    options={
                      draft.provider_id
                        ? models.map((model) => ({ value: model, label: model }))
                        : [{ value: '', label: t.chatAssistantFollowChatDefault }]
                    }
                  />
                </label>
              </section>

              <section className="kv-ext-panel space-y-3">
                <div className="kv-ext-panel-title !mb-0">{t.chatAssistantColor}</div>
                <div className="flex flex-wrap gap-2">
                  {assistantColors.map((color) => (
                    <button
                      key={color}
                      type="button"
                      onClick={() => updateDraft('color', color)}
                      className={`size-6 rounded-full border-2 transition-transform hover:scale-105 ${
                        draft.color === color
                          ? 'border-[var(--text)] ring-2 ring-[var(--theme-surface-border-strong)]'
                          : 'border-transparent'
                      }`}
                      style={{ backgroundColor: color }}
                      aria-label={t.chatAssistantSelectColorNamed.replace('{name}', color)}
                    />
                  ))}
                </div>
              </section>

              <section className="kv-ext-panel space-y-2">
                <div className="kv-ext-panel-title !mb-0">{t.chatAssistantCurrentConfig}</div>
                <div className="space-y-1 text-[12px] text-[var(--text-muted)]">
                  <div className="truncate">{t.chatAssistantConfigModel.replace('{name}', draft.model || t.chatAssistantFollowChatDefault)}</div>
                  <div className="truncate">{t.chatAssistantConfigMcp.replace('{n}', String(draftMcpIds.length))}</div>
                  <div className="truncate">{t.chatAssistantConfigSkills.replace('{n}', String(draftSkillIds.length))}</div>
                </div>
                {providers.length === 0 && (
                  <div className="rounded-lg bg-[var(--theme-surface-muted)] px-2.5 py-1.5 text-[11.5px] text-[var(--warning)]">
                    {t.chatAssistantNoProviders}
                  </div>
                )}
              </section>
            </div>
          </div>
        </div>
      </main>
    )
  }

  return (
    <section className="kv kv-ext-page assistant-center-root">
      {view === 'list' && renderList()}
      {view === 'detail' && renderDetail()}
      {view === 'edit' && renderEdit()}
    </section>
  )
}
