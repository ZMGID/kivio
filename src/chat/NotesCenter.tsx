import { FolderIcon as Folder, FolderIcon as FolderOpen } from '../components/FileIcon'
import { ErrorNotice } from '../components/AppNotice'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useWindowStore } from '../utils/windowStore'
import { ArrowLeft, Check, ChevronLeft, FolderInput, FolderPlus, NotebookPen, Pencil, Plus, Trash2 } from 'lucide-react'
import { Crepe } from '@milkdown/crepe'
import '@milkdown/crepe/theme/common/style.css'
import '@milkdown/crepe/theme/frame.css'
import { api, isTauriRuntime, type NoteMeta } from '../api/tauri'
import { Button, IconButton } from '../components/Button'
import { SearchInput } from '../settings/public/controls'
import { workspaceActivity } from './dock/workspaceActivity'
import { useT } from '../components/i18n'
import { confirmDialog } from '../components/dialogQueue'
import {
  discardNoteDraft,
  editNoteDraft,
  flushNoteDraft,
  noteDraftStore,
  noteOperationError,
  settleNoteDelete,
  showNote,
} from './notesDraftStore'
import './centerPages.css'

let noteNavigation = 0

function claimNoteNavigation() {
  noteNavigation += 1
  return noteNavigation
}

function noteNavigationCurrent(request: number) {
  return request === noteNavigation
}

/**
 * Obsidian 风格的一体化写作面：Milkdown Crepe 提供 markdown 原生 live-preview
 * （输入 `# ` 直接成标题、**粗体** 内联渲染，光标行才露语法）。Crepe 是非受控编辑器，
 * defaultValue 只设一次，靠 markdownUpdated 回传变更；切笔记时用 key 重挂即可。
 */
function MilkdownNoteEditor({
  initialMarkdown,
  onChange,
  flushMarkdownRef,
}: {
  initialMarkdown: string
  onChange: (markdown: string) => void
  flushMarkdownRef: { current: (() => void) | null }
}) {
  const rootRef = useRef<HTMLDivElement>(null)
  const onChangeRef = useRef(onChange)
  onChangeRef.current = onChange

  useEffect(() => {
    const el = rootRef.current
    if (!el) return
    const crepe = new Crepe({ root: el, defaultValue: initialMarkdown })
    let active = true
    let created = false
    let publishedMarkdown = initialMarkdown
    const flush = () => {
      if (!active || !created) return
      const markdown = crepe.getMarkdown()
      if (markdown === publishedMarkdown) return
      publishedMarkdown = markdown
      onChangeRef.current(markdown)
    }
    flushMarkdownRef.current = flush
    crepe.on((listener) => {
      listener.markdownUpdated((_ctx, markdown) => {
        if (!active) return
        publishedMarkdown = markdown
        onChangeRef.current(markdown)
      })
    })
    const ready = crepe.create().then(() => {
      if (!active) return
      created = true
      publishedMarkdown = crepe.getMarkdown()
    })
    return () => {
      active = false
      if (flushMarkdownRef.current === flush) flushMarkdownRef.current = null
      void ready.then(() => crepe.destroy())
    }
    // 挂载一次；切笔记由外层 key 触发重挂
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  return <div ref={rootRef} className="kv-note-editor min-h-full" />
}

function displayTitle(title: string | undefined, untitled: string): string {
  return title?.trim() || untitled
}

export function NotesCenter() {
  const t = useT()
  const [notes, setNotes] = useState<NoteMeta[]>([])
  const [folders, setFolders] = useState<string[]>([])
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [search, setSearch] = useState('')
  const [searchResult, setSearchResult] = useState<{ query: string; notes: NoteMeta[] } | null>(null)
  const [trashed, setTrashed] = useState<NoteMeta[] | null>(null)
  const [restoring, setRestoring] = useState(false)

  // 当前文件夹：null = 根目录（显示文件夹 + 散笔记），字符串 = 进入该文件夹
  const [currentFolder, setCurrentFolder] = useState<string | null>(null)
  // 文件夹命名弹框：WKWebView 不支持 window.prompt（恒返回 null），故用内联输入。
  // 输入走非受控 ref，规避中文 IME 合成期受控写回吞字（与编辑器同款处理）。
  const [folderDialog, setFolderDialog] = useState<
    | { mode: 'create'; assignNote?: Pick<NoteMeta, 'id' | 'folder'> }
    | { mode: 'rename'; original: string }
    | null
  >(null)
  const folderInputRef = useRef<HTMLInputElement>(null)
  // 「移动到文件夹」菜单：当前展开的笔记 id。
  const [moveMenuFor, setMoveMenuFor] = useState<string | null>(null)

  // 打开的笔记、草稿和保存队列在窗口 store 里，离开页面后仍在。
  // 标题/正文输入保持非受控：受控 input 在中文 IME 合成期被 React 写回 value 会打断输入。
  const [draft] = useWindowStore(noteDraftStore)
  const editing = draft.note
  const isEditing = editing !== null
  const flushMarkdownRef = useRef<(() => void) | null>(null)

  const loadNotes = useCallback(async () => {
    setError('')
    try {
      const [list, folderList] = await Promise.all([api.notesList(), api.notesFoldersList()])
      setNotes(list)
      setFolders(folderList)
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err))
    } finally {
      setLoading(false)
    }
  }, [])

  const openNotesFolder = useCallback(async () => {
    setError('')
    try {
      await api.notesOpenFolder()
    } catch (err) {
      setError(err instanceof Error ? err.message : t.chatNotesOpenFolderFailed)
    }
  }, [t])

  useEffect(() => {
    if (!isTauriRuntime()) {
      setLoading(false)
      setError(t.chatNotesAppOnly)
      return
    }
    void loadNotes()
  }, [loadNotes, t])

  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    let unsubscribe: (() => void) | null = null
    void api
      .notesDirPath()
      .then((dir) => {
        if (cancelled || !dir) return
        unsubscribe = workspaceActivity.subscribe(dir, (event) => {
          if (noteDraftStore.getSnapshot().note) return
          if (event.fs || event.truncated) void loadNotes()
        })
      })
      .catch(() => {})
    return () => {
      cancelled = true
      unsubscribe?.()
    }
  }, [loadNotes])

  const query = search.trim()
  const inTrash = trashed !== null
  useEffect(() => {
    if (!query || isEditing || inTrash || !isTauriRuntime()) return
    let cancelled = false
    const timer = setTimeout(() => {
      void api.notesSearch(query).then((matches) => {
        if (!cancelled) setSearchResult({ query, notes: matches })
      }).catch((err: unknown) => {
        if (cancelled) return
        setSearchResult({ query, notes: [] })
        setError(noteOperationError(err))
      })
    }, 180)
    return () => { cancelled = true; clearTimeout(timer) }
  }, [query, isEditing, inTrash, notes])

  const visibleNotes = useMemo(() => query
    ? searchResult?.query === query ? searchResult.notes : []
    : notes.filter((note) => note.folder.trim() === (currentFolder ?? '')),
  [query, searchResult, notes, currentFolder])

  const folderCounts = useMemo(() => {
    const counts = new Map<string, number>()
    for (const note of notes) {
      const f = note.folder.trim()
      if (f) counts.set(f, (counts.get(f) ?? 0) + 1)
    }
    return counts
  }, [notes])

  // 离开笔记页不是取消：把未落盘的草稿交给窗口里的保存队列，回来仍打开同一篇。
  useEffect(() => () => {
    claimNoteNavigation()
    flushMarkdownRef.current?.()
    void flushNoteDraft()
  }, [])

  const onEditorChange = useCallback((markdown: string) => {
    if (noteDraftStore.getSnapshot().session !== draft.session) return
    editNoteDraft({ content: markdown })
  }, [draft.session])

  const saveDraft = useCallback(() => {
    flushMarkdownRef.current?.()
    return flushNoteDraft()
  }, [])

  const reloadConflict = useCallback(async () => {
    const current = noteDraftStore.getSnapshot()
    if (!current.note || current.status !== 'conflict') return
    const confirmed = await confirmDialog({
      message: t.chatNotesReloadConfirm,
      confirmLabel: t.chatNotesReload,
      danger: true,
    })
    if (!confirmed || noteDraftStore.getSnapshot() !== current) return
    try {
      const note = await api.notesRead(current.note.id)
      if (noteDraftStore.getSnapshot() === current) showNote(note)
    } catch (err) {
      setError(noteOperationError(err))
    }
  }, [t])

  const openNote = useCallback(async (id: string) => {
    const request = claimNoteNavigation()
    const session = noteDraftStore.getSnapshot().session
    flushMarkdownRef.current?.()
    if (!await flushNoteDraft()) return
    if (!noteNavigationCurrent(request)) return
    if (noteDraftStore.getSnapshot().session !== session) return
    setError('')
    try {
      const note = await api.notesRead(id)
      if (!noteNavigationCurrent(request)) return
      showNote(note)
    } catch (err) {
      if (!noteNavigationCurrent(request)) return
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [])

  const backToList = useCallback(async () => {
    const request = claimNoteNavigation()
    const session = noteDraftStore.getSnapshot().session
    flushMarkdownRef.current?.()
    if (!await flushNoteDraft()) return
    if (!noteNavigationCurrent(request)) return
    if (noteDraftStore.getSnapshot().session !== session) return
    discardNoteDraft()
    void loadNotes()
  }, [loadNotes])

  const createNote = useCallback(async () => {
    const request = claimNoteNavigation()
    const session = noteDraftStore.getSnapshot().session
    flushMarkdownRef.current?.()
    if (!await flushNoteDraft()) return
    if (!noteNavigationCurrent(request)) return
    if (noteDraftStore.getSnapshot().session !== session) return
    setError('')
    const folder = currentFolder ?? ''
    try {
      const note = await api.notesCreate('', '', folder, 'user')
      if (!noteNavigationCurrent(request)) return
      await loadNotes()
      if (!noteNavigationCurrent(request)) return
      showNote(note)
    } catch (err) {
      if (!noteNavigationCurrent(request)) return
      setError(err instanceof Error ? err.message : String(err))
    }
  }, [loadNotes, currentFolder])

  const deleteNote = useCallback(
    async (id: string) => {
      const meta = notes.find((n) => n.id === id)
      const ok = await confirmDialog({
        message: t.chatNotesDeleteNoteConfirm.replace('{title}', () => displayTitle(meta?.title, t.chatNotesUntitled)),
        confirmLabel: t.dialogDelete,
        danger: true,
      })
      if (!ok) return
      setError('')
      try {
        if (noteDraftStore.getSnapshot().note?.id === id && !await saveDraft()) return
        await settleNoteDelete(id, () => api.notesDelete(id))
        setNotes((prev) => prev.filter((n) => n.id !== id))
        setSearchResult((prev) => prev && { ...prev, notes: prev.notes.filter((note) => note.id !== id) })
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err))
      }
    },
    [notes, saveDraft, t],
  )

  const openTrash = useCallback(async () => {
    const request = claimNoteNavigation()
    setError('')
    try {
      const deleted = await api.notesTrashList()
      if (noteNavigationCurrent(request)) setTrashed(deleted)
    } catch (err) {
      if (noteNavigationCurrent(request)) setError(noteOperationError(err))
    }
  }, [])

  const restoreNote = useCallback(async (id: string) => {
    setRestoring(true)
    setError('')
    try {
      await api.notesRestore(id)
      setTrashed((current) => current?.filter((note) => note.id !== id) ?? null)
      await loadNotes()
    } catch (err) {
      setError(noteOperationError(err))
    } finally {
      setRestoring(false)
    }
  }, [loadNotes])

  /* ===== 文件夹管理 ===== */
  const moveNoteToFolder = useCallback(
    async (note: NoteMeta, folder: string) => {
      setMoveMenuFor(null)
      setError('')
      try {
        if (note.folder === folder) return
        await api.notesUpdate(note.id, { folder: { before: note.folder, after: folder } })
        await loadNotes()
      } catch (err) {
        setError(noteOperationError(err))
      }
    },
    [loadNotes],
  )

  const createFolder = useCallback(() => {
    setFolderDialog({ mode: 'create' })
  }, [])

  const renameFolder = useCallback((name: string) => {
    setFolderDialog({ mode: 'rename', original: name })
  }, [])

  const submitFolderDialog = useCallback(async () => {
    if (!folderDialog) return
    const name = (folderInputRef.current?.value ?? '').trim()
    if (!name) return
    if (folderDialog.mode === 'rename' && name === folderDialog.original) {
      setFolderDialog(null)
      return
    }
    setError('')
    try {
      if (folderDialog.mode === 'create') {
        setFolders(await api.notesFolderCreate(name))
        if (folderDialog.assignNote) {
          const note = folderDialog.assignNote
          await api.notesUpdate(note.id, { folder: { before: note.folder, after: name } })
          await loadNotes()
        }
      } else {
        await api.notesFolderRename(folderDialog.original, name)
        if (currentFolder === folderDialog.original) setCurrentFolder(name)
        await loadNotes()
      }
      setFolderDialog(null)
    } catch (err) {
      setError(noteOperationError(err))
    }
  }, [folderDialog, currentFolder, loadNotes])

  const deleteFolder = useCallback(
    async (name: string) => {
      const ok = await confirmDialog({
        message: t.chatNotesDeleteFolderConfirm.replace('{name}', () => name),
        confirmLabel: t.dialogDelete,
        danger: true,
      })
      if (!ok) return
      setError('')
      try {
        await api.notesFolderDelete(name)
        if (currentFolder === name) setCurrentFolder(null)
        await loadNotes()
      } catch (err) {
        setError(err instanceof Error ? err.message : String(err))
      }
    },
    [currentFolder, loadNotes, t],
  )

  /* ===== 编辑器态 ===== */
  if (editing) {
    const saveStatus = {
      idle: '', pending: t.chatNotesPending, saving: t.annotateSaving, saved: t.saved,
      error: t.chatNotesSaveFailed, conflict: t.chatNotesSaveFailed,
    }[draft.status]
    return (
      <section className="kv kv-ext-page assistant-center-root">
        <div className="kv-notes-editor-shell">
          <div className="flex shrink-0 items-center justify-between gap-3 border-b border-[var(--theme-surface-border)] pb-3">
            <Button variant="ghost" size="sm" onClick={() => void backToList()}>
              <ArrowLeft size={14} />
              {t.chatNotesBack}
            </Button>
            <div className="flex shrink-0 items-center gap-2">
              <span role="status" className="text-[12px] text-[var(--text-muted)]">
                {saveStatus}
              </span>
              <IconButton
                size="sm"
                variant="ghost"
                label={t.chatDelete}
                onClick={() => void deleteNote(editing.id)}
              >
                <Trash2 size={15} />
              </IconButton>
            </div>
          </div>

          <input
            key={`${editing.id}:${draft.session}`}
            type="text"
            defaultValue={draft.title}
            onChange={(e) => {
              editNoteDraft({ title: e.target.value })
            }}
            placeholder={t.chatNotesUntitled}
            className="mt-5 w-full shrink-0 bg-transparent text-[26px] font-semibold tracking-normal text-[var(--text)] placeholder:text-[var(--text-faint)] focus:outline-none"
          />
          <div className="custom-scrollbar mt-3 min-h-0 flex-1 overflow-y-auto">
            <MilkdownNoteEditor
              key={`${editing.id}:${draft.session}`}
              initialMarkdown={draft.content}
              onChange={onEditorChange}
              flushMarkdownRef={flushMarkdownRef}
            />
          </div>

          <ErrorNotice
            message={error || (draft.status === 'conflict' ? t.chatNotesConflict : draft.status === 'error' ? draft.error : '')}
            actionLabel={draft.status === 'conflict' ? t.chatNotesReload : draft.status === 'error' ? t.chatNotesRetrySave : undefined}
            onAction={draft.status === 'conflict' ? () => void reloadConflict() : () => void saveDraft()}
          />
        </div>
      </section>
    )
  }

  /* ===== 回收站 ===== */
  if (trashed) {
    return (
      <section className="kv kv-ext-page assistant-center-root">
        <header className="kv-ext-header">
          <div className="kv-ext-inner">
            <div className="kv-ext-heading">
              <div className="kv-ext-heading-title" data-tauri-drag-region="false">
                <Button variant="ghost" size="sm" onClick={() => { setTrashed(null); setError('') }}>
                  <ArrowLeft size={14} />{t.chatNavNotes}
                </Button>
                <h1>{t.chatNotesTrash}</h1>
              </div>
            </div>
          </div>
        </header>
        <main className="kv-ext-scroll custom-scrollbar">
          <div className="kv-ext-inner">
            <ErrorNotice message={error} />
            {trashed.length === 0 ? (
              <div className="kv-ext-empty chat-motion-fade-up">
                <span className="kv-ext-empty-icon" aria-hidden="true">
                  <Trash2 size={20} strokeWidth={1.6} />
                </span>
                <h2>{t.chatNotesTrash}</h2>
                <p>{t.chatNotesTrashEmpty}</p>
              </div>
            ) : (
              <div className="kv-notes-list">
                {trashed.map((note) => (
                  <div key={note.id} className="kv-notes-row cursor-default">
                    <span className="kv-notes-row-icon" aria-hidden="true">
                      <NotebookPen size={15} strokeWidth={1.7} />
                    </span>
                    <div className="min-w-0 flex-1">
                      <h2 className="m-0 truncate text-[14px] font-medium text-[var(--text)]">{displayTitle(note.title, t.chatNotesUntitled)}</h2>
                      {note.preview && <p className="m-0 mt-0.5 truncate text-xs text-[var(--text-muted)]">{note.preview}</p>}
                    </div>
                    <Button size="sm" variant="ghost" disabled={restoring} onClick={() => void restoreNote(note.id)}>
                      {t.chatNotesRestore}
                    </Button>
                  </div>
                ))}
              </div>
            )}
          </div>
        </main>
      </section>
    )
  }

  /* ===== 列表态 ===== */
  const atRoot = currentFolder === null
  const showFolders = atRoot && !search.trim() && folders.length > 0
  const emptyEverything = !showFolders && visibleNotes.length === 0

  return (
    <section className="kv kv-ext-page assistant-center-root">
      <header className="kv-ext-header">
        <div className="kv-ext-inner">
          <div className="kv-ext-heading">
            <div className="kv-ext-heading-title" data-tauri-drag-region="false">
              <h1>{t.chatNavNotes}</h1>
            </div>
            <div className="kv-ext-actions" data-tauri-drag-region="false">
              <SearchInput
                className="w-[200px]"
                value={search}
                onChange={(value) => { setSearch(value); setError('') }}
                placeholder={t.chatNotesSearchPlaceholder}
                aria-label={t.chatNotesSearchPlaceholder}
                clearLabel={t.dialogClear}
              />
              <Button variant="ghost" onClick={() => void openTrash()}>
                <Trash2 size={14} />{t.chatNotesTrash}
              </Button>
              <Button variant="ghost" onClick={() => void openNotesFolder()}>
                <FolderOpen open size={14} />
                {t.chatNotesOpenFolder}
              </Button>
              {atRoot && (
                <Button variant="ghost" onClick={() => void createFolder()}>
                  <FolderPlus size={14} />
                  {t.dockNewFolder}
                </Button>
              )}
              <Button variant="primary" onClick={() => void createNote()}>
                <Plus size={14} strokeWidth={1.75} />
                {t.chatNotesNewNote}
              </Button>
            </div>
          </div>
        </div>
      </header>

      <main className="kv-ext-scroll custom-scrollbar">
        <div className="kv-ext-inner">
          {/* 返回根目录 */}
          {currentFolder !== null && (
            <button
              type="button"
              onClick={() => setCurrentFolder(null)}
              className="kv-notes-breadcrumb"
            >
              <ChevronLeft size={14} />
              <span>{t.chatNavNotes}</span>
              <span className="opacity-45">/</span>
              <span className="font-medium text-[var(--text)]">{currentFolder}</span>
            </button>
          )}

          {error && <ErrorNotice message={error} />}

          {(loading && notes.length === 0) || (query && searchResult?.query !== query && isTauriRuntime()) ? (
            <div className="flex flex-col gap-2.5">
              {Array.from({ length: 3 }, (_, i) => (
                <div key={i} className="kv-skeleton h-12 w-full rounded-xl" />
              ))}
            </div>
          ) : (
            <>
              {/* 文件夹网格 */}
              {showFolders && (
                <div className="kv-notes-folders">
                  {folders.map((name) => {
                    const count = folderCounts.get(name) ?? 0
                    return (
                      <div
                        key={name}
                        role="button"
                        tabIndex={0}
                        onClick={() => setCurrentFolder(name)}
                        onKeyDown={(e) => {
                          if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                            e.preventDefault()
                            setCurrentFolder(name)
                          }
                        }}
                        className="kv-notes-folder-card group"
                      >
                        <Folder size={18} className="shrink-0 text-[var(--text-muted)]" />
                        <div className="min-w-0 flex-1">
                          <div className="truncate text-[13.5px] font-medium text-[var(--text)]">
                            {name}
                          </div>
                        </div>
                        {count > 0 && <span className="kv-ext-pill group-hover:hidden">{count}</span>}
                        <div className="hidden shrink-0 items-center gap-0.5 group-hover:flex group-focus-within:flex">
                          <IconButton
                            size="xs"
                            variant="ghost"
                            label={t.chatRename}
                            onClick={(e) => {
                              e.stopPropagation()
                              void renameFolder(name)
                            }}
                          >
                            <Pencil size={13} />
                          </IconButton>
                          <IconButton
                            size="xs"
                            variant="ghost"
                            label={t.chatDelete}
                            onClick={(e) => {
                              e.stopPropagation()
                              void deleteFolder(name)
                            }}
                          >
                            <Trash2 size={13} />
                          </IconButton>
                        </div>
                      </div>
                    )
                  })}
                </div>
              )}

              {/* 空状态 */}
              {emptyEverything ? (
                <div className="kv-ext-empty chat-motion-fade-up">
                  <span className="kv-ext-empty-icon" aria-hidden="true">
                    <NotebookPen size={22} strokeWidth={1.6} />
                  </span>
                  <h2>{search.trim() ? t.chatNotesNoMatch : currentFolder ? t.chatNotesEmptyFolder : t.chatNotesEmptyRecent}</h2>
                  {!search.trim() && (
                    <div className="kv-ext-empty-actions" data-tauri-drag-region="false">
                      <Button variant="primary" onClick={() => void createNote()}>
                        <Plus size={14} strokeWidth={1.75} />
                        {t.chatNotesNewNote}
                      </Button>
                    </div>
                  )}
                </div>
              ) : (
                visibleNotes.length > 0 && (
                  <div className="kv-notes-list">
                    {visibleNotes.map((note) => (
                      <article
                        key={note.id}
                        role="button"
                        tabIndex={0}
                        onClick={() => void openNote(note.id)}
                        onKeyDown={(e) => {
                          if (e.target === e.currentTarget && (e.key === 'Enter' || e.key === ' ')) {
                            e.preventDefault()
                            void openNote(note.id)
                          }
                        }}
                        className="kv-notes-row group"
                      >
                        <span className="kv-notes-row-icon" aria-hidden="true">
                          <NotebookPen size={16} strokeWidth={1.7} />
                        </span>
                        <div className="min-w-0 flex-1">
                          <h3 className="m-0 truncate text-[14px] font-medium text-[var(--text)]">
                            {displayTitle(note.title, t.chatNotesUntitled)}
                          </h3>
                          {query ? (
                            <div className="mt-1 min-w-0 text-xs text-[var(--text-muted)]">
                              <p className="m-0">{note.folder || t.chatNotesLibraryRoot}</p>
                              {note.preview && <p className="m-0 mt-0.5 line-clamp-2">{note.preview}</p>}
                            </div>
                          ) : note.preview ? (
                            <p className="m-0 mt-0.5 truncate text-[12px] text-[var(--text-muted)]">{note.preview}</p>
                          ) : null}
                        </div>
                        <div className="flex shrink-0 items-center gap-0.5">
                          <div className="relative">
                            <IconButton
                              size="sm"
                              variant="ghost"
                              label={t.chatNotesMoveToFolder}
                              className={`transition-opacity ${moveMenuFor === note.id ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'}`}
                              onClick={(e) => {
                                e.stopPropagation()
                                setMoveMenuFor((prev) => (prev === note.id ? null : note.id))
                              }}
                            >
                              <FolderInput size={14} />
                            </IconButton>
                            {moveMenuFor === note.id && (
                              <>
                                <div
                                  className="fixed inset-0 z-40"
                                  onClick={(e) => {
                                    e.stopPropagation()
                                    setMoveMenuFor(null)
                                  }}
                                />
                                <div
                                  className="custom-scrollbar absolute right-0 z-50 mt-1 max-h-64 w-44 overflow-auto kv-menu"
                                  onClick={(e) => e.stopPropagation()}
                                >
                                  <button
                                    type="button"
                                    className="kv-menu-item"
                                    onClick={() => void moveNoteToFolder(note, '')}
                                  >
                                    {note.folder.trim() === '' && <Check size={12} className="text-accent" />}
                                    <span className={note.folder.trim() === '' ? '' : 'ml-[18px]'}>{t.chatNotesLibraryRoot}</span>
                                  </button>
                                  {folders.map((f) => (
                                    <button
                                      key={f}
                                      type="button"
                                      className="kv-menu-item truncate"
                                      onClick={() => void moveNoteToFolder(note, f)}
                                    >
                                      {note.folder.trim() === f && <Check size={12} className="text-accent" />}
                                      <span className={`truncate ${note.folder.trim() === f ? '' : 'ml-[18px]'}`}>{f}</span>
                                    </button>
                                  ))}
                                  <div className="my-1 border-t border-[var(--theme-surface-border)]" />
                                  <button
                                    type="button"
                                    className="kv-menu-item"
                                    onClick={() => {
                                      setMoveMenuFor(null)
                                      setFolderDialog({ mode: 'create', assignNote: note })
                                    }}
                                  >
                                    <FolderPlus size={12} />
                                    {t.chatNotesNewFolderEllipsis}
                                  </button>
                                </div>
                              </>
                            )}
                          </div>
                          <IconButton
                            size="sm"
                            variant="ghost"
                            label={t.chatDelete}
                            className={`transition-opacity ${moveMenuFor === note.id ? 'opacity-100' : 'opacity-0 group-hover:opacity-100 group-focus-within:opacity-100'}`}
                            onClick={(e) => {
                              e.stopPropagation()
                              void deleteNote(note.id)
                            }}
                          >
                            <Trash2 size={14} />
                          </IconButton>
                        </div>
                      </article>
                    ))}
                  </div>
                )
              )}
            </>
          )}
        </div>
      </main>

      {folderDialog && (
        <div
          className="kv-modal-backdrop kv-modal-backdrop--portal"
          onMouseDown={() => setFolderDialog(null)}
        >
          <div
            className="kv kv-modal"
            onMouseDown={(e) => e.stopPropagation()}
          >
            <h3 className="m-0 text-[14px] font-semibold text-[var(--text)]">
              {folderDialog.mode === 'create' ? t.dockNewFolder : t.chatRename}
            </h3>
            <input
              ref={folderInputRef}
              autoFocus
              defaultValue={folderDialog.mode === 'rename' ? folderDialog.original : ''}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault()
                  void submitFolderDialog()
                }
                if (e.key === 'Escape') setFolderDialog(null)
              }}
              placeholder={t.chatNotesFolderNamePlaceholder}
              className="kv-input mt-3"
            />
            <div className="mt-4 flex justify-end gap-2">
              <Button variant="ghost" size="sm" onClick={() => setFolderDialog(null)}>
                {t.cancel}
              </Button>
              <Button variant="primary" size="sm" onClick={() => void submitFolderDialog()}>
                {t.chatNotesConfirm}
              </Button>
            </div>
          </div>
        </div>
      )}
    </section>
  )
}
