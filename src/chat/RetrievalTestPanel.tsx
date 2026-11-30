// 检索测试台（D1）：选库 + 输入查询 → 走与 knowledge_search 完全相同的检索核心，
// 分阶段展示向量/关键词命中、融合、重排(含降级)、阈值/去重淘汰与耗时。
import { useState } from 'react'
import { Check, Copy, Search } from 'lucide-react'
import { copyToClipboard } from '../utils/clipboard'
import { useT } from '../components/i18n'
import { Button } from '../components/Button'
import { ErrorNotice } from '../components/AppNotice'
import { TextArea } from '../settings/public/controls'
import {
  kbRetrievalTest,
  type KnowledgeLibrary,
  type RetrievalResponse,
  type RetrievalCandidate,
  type RetrievalDecision,
} from './knowledgeBase'

const DECISION_CLASS: Record<RetrievalDecision, string> = {
  kept: 'bg-[var(--success)]/12 text-[var(--success)]',
  duplicate: 'bg-[var(--warning)]/14 text-[var(--warning)]',
  below_threshold: 'bg-[var(--theme-surface-muted)] text-[var(--text-muted)]',
  truncated: 'bg-[var(--theme-surface-muted)] text-[var(--text-muted)]',
}

function num(n: number | undefined, digits = 4): string {
  return n == null ? '—' : n.toFixed(digits)
}

// 片段单元格：hover 显示复制按钮，点击复制原文并给对勾反馈。
function SnippetCell({ text }: { text: string }) {
  const t = useT()
  const [copied, setCopied] = useState(false)
  const handleCopy = () => {
    void copyToClipboard(text).then((ok) => {
      if (!ok) return
      setCopied(true)
      window.setTimeout(() => setCopied(false), 1500)
    })
  }
  return (
    <td className="min-w-[240px] px-3 py-2.5 text-[var(--text-muted)]">
      <div className="group/snip flex items-start gap-1.5">
        <span className="line-clamp-2 flex-1">{text}</span>
        <button
          type="button"
          onClick={handleCopy}
          className="shrink-0 rounded p-1 text-[var(--text-faint)] opacity-0 transition-opacity hover:bg-[var(--theme-surface-hover)] hover:text-[var(--text)] focus-visible:opacity-100 group-hover/snip:opacity-100"
          title={copied ? t.lensCopied : t.chatRetrievalCopySnippet}
          aria-label={copied ? t.lensCopied : t.chatRetrievalCopySnippet}
        >
          {copied ? <Check size={13} className="text-[var(--success)]" /> : <Copy size={13} />}
        </button>
      </div>
    </td>
  )
}

function rank(n: number | undefined): string {
  return n == null ? '—' : String(n + 1)
}

export function RetrievalTestPanel({ libraries }: { libraries: KnowledgeLibrary[] }) {
  const t = useT()
  const [selected, setSelected] = useState<string[]>([])
  const [query, setQuery] = useState('')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [result, setResult] = useState<RetrievalResponse | null>(null)

  const toggle = (id: string) =>
    setSelected((cur) => (cur.includes(id) ? cur.filter((x) => x !== id) : [...cur, id]))

  const run = async () => {
    if (!query.trim() || selected.length === 0) return
    setBusy(true)
    setError(null)
    try {
      setResult(await kbRetrievalTest(selected, query.trim()))
    } catch (e) {
      setError(String(e))
      setResult(null)
    } finally {
      setBusy(false)
    }
  }

  const cands = result?.candidates ?? []

  const decisionLabel: Record<RetrievalDecision, string> = {
    kept: t.chatRetrievalDecisionKept,
    duplicate: t.chatRetrievalDecisionDuplicate,
    below_threshold: t.chatRetrievalDecisionBelowThreshold,
    truncated: t.chatRetrievalDecisionTruncated,
  }

  return (
    <div key="test" className="chat-motion-tab-in space-y-4">
      {libraries.length === 0 ? (
        <div className="kv-ext-empty chat-motion-fade-up">
          <span className="kv-ext-empty-icon" aria-hidden="true">
            <Search size={20} strokeWidth={1.6} />
          </span>
          <h2>{t.chatKnowledgeTabTest}</h2>
          <p>{t.chatRetrievalEmptyHint}</p>
        </div>
      ) : (
        <>
          <div className="kv-ext-panel space-y-3.5">
            {/* 选库 */}
            <div className="flex flex-wrap gap-2">
              {libraries.map((l) => (
                <button
                  key={l.id}
                  type="button"
                  onClick={() => toggle(l.id)}
                  data-tauri-drag-region="false"
                  className={`rounded-full border px-3 py-1 text-[12px] font-medium transition-colors ${
                    selected.includes(l.id)
                      ? 'border-[var(--accent)] bg-[var(--accent-soft)] text-[var(--accent)]'
                      : 'border-[var(--theme-surface-border)] bg-[var(--theme-surface)] text-[var(--text-muted)] hover:border-[var(--theme-surface-border-strong)] hover:text-[var(--text)]'
                  }`}
                >
                  {l.name}
                  <span className="ml-1.5 text-[11px] tabular-nums opacity-70">{l.chunkCount}</span>
                </button>
              ))}
            </div>

            {/* 查询 */}
            <div className="flex items-stretch gap-2">
              <TextArea
                value={query}
                onChange={setQuery}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) void run()
                }}
                placeholder={t.chatRetrievalQueryPlaceholder}
                aria-label={t.chatRetrievalQueryPlaceholder}
                rows={2}
                maxRows={6}
                className="min-w-0 flex-1"
              />
              <Button
                variant="primary"
                onClick={() => void run()}
                disabled={busy || !query.trim() || selected.length === 0}
                className="shrink-0 self-end"
                data-tauri-drag-region="false"
              >
                <Search size={14} />
                {busy ? t.chatRetrievalRunning : t.chatRetrievalRun}
              </Button>
            </div>
          </div>

          <ErrorNotice message={error} />

          {result && (
            <div className="space-y-3">
              {/* 概览：配置 + 耗时 + rerank 状态 */}
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[12px] text-[var(--text-muted)]">
                <span>
                  {t.chatRetrievalOverviewConfig
                    .replace('{candidates}', String(result.effectiveConfig.candidateK))
                    .replace('{context}', String(result.effectiveConfig.contextTopK))
                    .replace('{vector}', String(result.effectiveConfig.weightVector))
                    .replace('{keyword}', String(result.effectiveConfig.weightKeyword))}
                  {result.effectiveConfig.minScore > 0 &&
                    t.chatRetrievalOverviewThreshold.replace('{x}', String(result.effectiveConfig.minScore))}
                </span>
                <span className="tabular-nums">
                  {t.chatRetrievalOverviewTimings
                    .replace('{embed}', String(result.timings.embedMs))
                    .replace('{search}', String(result.timings.searchMs))
                    .replace('{rerank}', String(result.timings.rerankMs))
                    .replace('{total}', String(result.timings.totalMs))}
                </span>
                <RerankBadge status={result.rerankStatus} />
              </div>

              {result.warnings?.map((warning) => (
                <p key={warning} className="m-0 break-words text-xs text-[var(--text-muted)]">{warning}</p>
              ))}
              {cands.length === 0 ? (
                result.warnings?.length ? null : <p className="text-[13px] text-[var(--text-muted)]">{t.chatRetrievalNoCandidates}</p>
              ) : (
                <div className="overflow-x-auto rounded-xl border border-[var(--theme-surface-border)] bg-[var(--theme-surface)]">
                  <table className="w-full min-w-[760px] text-left text-[12px]">
                    <thead className="bg-[var(--theme-surface-soft)] text-[var(--text-muted)]">
                      <tr className="whitespace-nowrap">
                        <th className="px-3 py-2.5 font-medium">{t.chatRetrievalColStatus}</th>
                        <th className="px-3 py-2.5 font-medium">{t.chatRetrievalColSource}</th>
                        <th className="px-3 py-2.5 text-right font-medium">{t.chatRetrievalColVectorRank}</th>
                        <th className="px-3 py-2.5 text-right font-medium">{t.chatRetrievalColVectorDistance}</th>
                        <th className="px-3 py-2.5 text-right font-medium">{t.chatRetrievalColKeywordRank}</th>
                        <th className="px-3 py-2.5 text-right font-medium">{t.chatRetrievalColFusedScore}</th>
                        <th className="px-3 py-2.5 text-right font-medium">{t.chatRetrievalColRerankScore}</th>
                        <th className="px-3 py-2.5 font-medium">{t.chatRetrievalColSnippet}</th>
                      </tr>
                    </thead>
                    <tbody>
                      {cands.map((c: RetrievalCandidate) => (
                        <tr
                          key={`${c.kbId}:${c.chunkId}`}
                          className="border-t border-[var(--theme-surface-border)] align-top"
                        >
                          <td className="whitespace-nowrap px-3 py-2.5">
                            <span className={`inline-block rounded-full px-2 py-0.5 text-[11px] font-medium ${DECISION_CLASS[c.decision]}`}>
                              {c.finalRank != null ? `#${c.finalRank + 1} ` : ''}
                              {decisionLabel[c.decision]}
                            </span>
                          </td>
                          <td className="px-3 py-2.5 text-[var(--text)]">
                            <div
                              className="max-w-[9rem] truncate"
                              title={c.docName + (c.headingPath ? ` — ${c.headingPath}` : '')}
                            >
                              {c.docName}
                              {c.headingPath && <span className="text-[var(--text-faint)]"> — {c.headingPath}</span>}
                            </div>
                          </td>
                          <td className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-[var(--text-muted)]">{rank(c.vectorRank)}</td>
                          <td className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-[var(--text-muted)]">{num(c.vectorDistance)}</td>
                          <td className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-[var(--text-muted)]">{rank(c.keywordRank)}</td>
                          <td className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-[var(--text-muted)]">{num(c.fusedScore, 5)}</td>
                          <td className="whitespace-nowrap px-3 py-2.5 text-right tabular-nums text-[var(--text-muted)]">{num(c.rerankScore)}</td>
                          <SnippetCell text={c.text} />
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}
            </div>
          )}
        </>
      )}
    </div>
  )
}

function RerankBadge({ status }: { status: RetrievalResponse['rerankStatus'] }) {
  const t = useT()
  if (status.state === 'off') return <span className="text-[var(--text-faint)]">{t.chatRetrievalRerankOff}</span>
  if (status.state === 'ok') return <span className="text-[var(--success)]">{t.chatRetrievalRerankApplied}</span>
  return (
    <span className="text-[var(--danger)]" title={status.error}>
      {t.chatRetrievalRerankFailed}
    </span>
  )
}
