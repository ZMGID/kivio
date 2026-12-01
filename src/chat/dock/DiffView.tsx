// 轻量 Diff 渲染：文件分组卡片 + hunk 行级着色 + 行号 + 词级差异高亮。
// 大 patch 按文件默认折叠（点击展开），不做 IntersectionObserver ——
// 折叠态本来就不渲染 hunk 行，成本已可控。
import { useEffect, useMemo, useRef, useState } from 'react'
import { ChevronDown, ChevronRight } from 'lucide-react'
import { FileIcon } from '../../components/FileIcon'
import { i18n, type Lang } from '../../components/i18n'
import { countDiffStats, intralineRanges, parseDiff, type DiffFile, type DiffLine } from './diffParse'

type DiffViewProps = {
  patch: string
  truncated?: boolean
  lang: Lang
  /** patch 为空时的占位文案；不传则不渲染空态。 */
  emptyText?: string
  /** 打开时自动展开并滚动定位的目标文件路径。 */
  focusPath?: string
  focusNonce?: number
}

function normalizeDiffPath(path: string): string {
  return path.replace(/\\/g, '/').replace(/^(\/\/\?\/|\.\/*)/, '')
}

function fileMatchesFocus(file: DiffFile, focusPath?: string): boolean {
  if (!focusPath) return false
  const target = normalizeDiffPath(focusPath)
  if (!target) return false
  const candidates = [file.newPath, file.oldPath].filter(Boolean).map(normalizeDiffPath)
  return candidates.some((candidate) => candidate === target || candidate.endsWith(`/${target}`) || target.endsWith(`/${candidate}`))
}

/** 行内容：有词级差异区间时中段加深色底。 */
function LineContent({ line, range }: { line: DiffLine; range?: [number, number] }) {
  if (!range) return <>{line.content || ' '}</>
  const [start, end] = range
  const mark = line.type === 'add' ? 'rounded-[2px] bg-emerald-500/25' : 'rounded-[2px] bg-red-500/25'
  return (
    <>
      {line.content.slice(0, start)}
      <span className={mark}>{line.content.slice(start, end)}</span>
      {line.content.slice(end) || ' '}
    </>
  )
}

function DiffFileCard({
  file,
  defaultOpen,
  focused,
  focusNonce,
  lang,
}: {
  file: DiffFile
  defaultOpen: boolean
  focused?: boolean
  focusNonce?: number
  lang: Lang
}) {
  const t = i18n[lang]
  const [open, setOpen] = useState(defaultOpen || Boolean(focused))
  const cardRef = useRef<HTMLDivElement>(null)
  const { adds, dels } = useMemo(() => countDiffStats(file), [file])
  const hunkRanges = useMemo(() => file.hunks.map((hunk) => intralineRanges(hunk.lines)), [file])
  const displayPath = file.isRenamed && file.oldPath && file.newPath && file.oldPath !== file.newPath
    ? `${file.oldPath} → ${file.newPath}`
    : (file.newPath || file.oldPath)

  useEffect(() => {
    setOpen(defaultOpen || Boolean(focused))
  }, [defaultOpen, file, focused])

  useEffect(() => {
    if (!focused) return
    setOpen(true)
    cardRef.current?.scrollIntoView?.({ block: 'start' })
  }, [focused, focusNonce])

  return (
    <div ref={cardRef} className="overflow-hidden rounded-md border border-neutral-200/80" data-diff-file={file.newPath || file.oldPath}>
      <button
        type="button"
        className="flex w-full items-center gap-1.5 bg-neutral-100/60 px-2 py-1.5 text-left transition-colors hover:bg-neutral-100"
        onClick={() => setOpen((prev) => !prev)}
      >
        {open ? (
          <ChevronDown size={13} strokeWidth={2} className="shrink-0 text-neutral-400" />
        ) : (
          <ChevronRight size={13} strokeWidth={2} className="shrink-0 text-neutral-400" />
        )}
        <FileIcon name={file.isDeleted ? file.oldPath : (file.newPath || file.oldPath)} size={14} className="shrink-0" />
        <span className="min-w-0 flex-1 truncate font-mono text-[11px] text-neutral-700">
          {file.isDeleted ? file.oldPath : displayPath}
        </span>
        {file.isNew && (
          <span className="shrink-0 rounded bg-emerald-500/15 px-1 text-[10px] text-success">
            {t.dockDiffNewFile}
          </span>
        )}
        {file.isDeleted && (
          <span className="shrink-0 rounded bg-red-500/15 px-1 text-[10px] text-danger">
            {t.dockDiffDeletedFile}
          </span>
        )}
        {file.isRenamed && !file.isNew && !file.isDeleted && (
          <span className="shrink-0 rounded bg-sky-500/15 px-1 text-[10px] text-sky-700 dark:text-sky-300">
            {t.dockDiffRenamedFile}
          </span>
        )}
        {file.isBinary && (
          <span className="shrink-0 rounded bg-neutral-500/15 px-1 text-[10px] text-neutral-500">
            {t.dockDiffBinary}
          </span>
        )}
        <span className="shrink-0 font-mono text-[10px]">
          {adds > 0 && <span className="text-success">+{adds}</span>}
          {adds > 0 && dels > 0 && ' '}
          {dels > 0 && <span className="text-danger">−{dels}</span>}
        </span>
      </button>
      {open && !file.isBinary && (
        <div className="custom-scrollbar overflow-x-auto">
          {file.hunks.map((hunk, hunkIndex) => (
            <div key={hunkIndex}>
              {/* 自合成的伪 diff 头（@@ @@）没信息量，只有真 @@ -a +b 头才显示分隔条。 */}
              {/^@@ -\d/.test(hunk.header) && hunkIndex > 0 && (
                <div className="bg-sky-500/10 px-2 py-0.5 font-mono text-[10px] text-sky-700 dark:text-sky-300">
                  {hunk.header}
                </div>
              )}
              {/* w-max + min-w-full：横向滚动时行底色跟着最长行铺满，不然短行右侧缺色。 */}
              <pre className="w-max min-w-full font-mono text-[11px] leading-[1.6]">
                {hunk.lines.map((line, lineIndex) => (
                  <div
                    key={lineIndex}
                    className={
                      line.type === 'add'
                        ? 'flex bg-emerald-500/10 text-emerald-900 dark:text-emerald-100'
                        : line.type === 'del'
                          ? 'flex bg-red-500/10 text-red-900 dark:text-red-100'
                          : 'flex text-neutral-600'
                    }
                  >
                    <span
                      className={`w-9 shrink-0 select-none border-r pr-1.5 text-right tabular-nums ${
                        line.type === 'add'
                          ? 'border-emerald-500/20 text-emerald-700/60 dark:text-emerald-300/50'
                          : line.type === 'del'
                            ? 'border-red-500/20 text-red-700/60 dark:text-red-300/50'
                            : 'border-neutral-500/15 text-neutral-400/80 dark:text-neutral-500/80'
                      }`}
                    >
                      {(line.type === 'del' ? line.oldNo : line.newNo) ?? ''}
                    </span>
                    <span className="min-w-0 flex-1 whitespace-pre pl-2">
                      <LineContent line={line} range={hunkRanges[hunkIndex]?.get(lineIndex)} />
                    </span>
                  </div>
                ))}
              </pre>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

export function DiffView({ patch, truncated = false, lang, emptyText, focusPath, focusNonce }: DiffViewProps) {
  const t = i18n[lang]
  const files = useMemo(() => parseDiff(patch), [patch])
  const focusedIndex = useMemo(
    () => (focusPath ? files.findIndex((file) => fileMatchesFocus(file, focusPath)) : -1),
    [files, focusPath],
  )

  if (files.length === 0 && !truncated) {
    return emptyText ? (
      <div className="px-3 py-6 text-center text-[12px] text-neutral-400 dark:text-neutral-500">
        {emptyText}
      </div>
    ) : null
  }

  return (
    <div className="flex flex-col gap-2">
      {truncated && (
        <div className="rounded-md bg-amber-500/10 px-2 py-1.5 text-[11px] text-warning">
          {t.dockDiffTruncated}
        </div>
      )}
      {files.map((file, index) => (
        <DiffFileCard
          key={`${file.oldPath}->${file.newPath}:${index}`}
          file={file}
          lang={lang}
          defaultOpen={files.length <= 3}
          focused={index === focusedIndex}
          focusNonce={focusNonce}
        />
      ))}
    </div>
  )
}
