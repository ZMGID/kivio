import { memo, useEffect, useRef, useState } from 'react'
import { KivioBlob, type BlobMood } from './KivioBlob'
import { getCoarse, getSnapshot, useStreamCoarse } from './streamingStore'
import { resolveBlobMood } from './kivioBlobSim'
import { isAskUserToolName } from './askUserTools'
import { antigravitySchedule, externalBackgroundWaitLabel, isNativeWaitToolCall } from './segments'
import { useStatusQuip } from './blobQuips'
import { useConversationTransition } from './conversationTransitionStore'
import { IrcStatus } from './IrcStatus'
import { i18n, type Lang } from '../components/i18n'
import type { ChatRetryStatusPayload } from '../generated/chatProtocol'
import { BotAvatar } from './bots/BotAvatar'
import { getMomoBlobCharacter } from './bots/botAvatarUtils'
import { findBotById, resolveBotInkColor, useBotsSnapshot } from './bots/botsStore'

export const StreamStatusLogo = memo(function StreamStatusLogo({
  size = 28,
  mood = 'idle',
  paused = false,
  botId,
  conversationId,
}: {
  size?: number
  mood?: BlobMood
  paused?: boolean
  botId?: string | null
  conversationId?: string | null
}) {
  const { bots } = useBotsSnapshot()
  const bot =
    findBotById(bots, botId)
    ?? (conversationId ? bots.find((b) => b.homeConversationId === conversationId) : undefined)

  if (!bot) {
    return <KivioBlob size={size} mood={mood} paused={paused} />
  }

  if (bot.avatar.kind !== 'mascot') {
    return (
      <BotAvatar
        avatar={bot.avatar}
        color={bot.color}
        size={Math.round(size * 0.86)}
        paused={bot.paused}
      />
    )
  }

  const inkColor = resolveBotInkColor(bot.color, bot.avatar.id)
  return (
    <KivioBlob
      size={size}
      mood={mood}
      paused={paused || bot.paused}
      character={getMomoBlobCharacter(bot.avatar.id, inkColor)}
      label={bot.name}
    />
  )
})

function toolName(tool: { tool_name?: string; toolName?: string; name?: string }): string {
  return tool.tool_name || tool.toolName || tool.name || ''
}

/** 刚收工后小得意的窗口：happy 脸 + 蹦一下（+ 可能一句「搞定」）。 */
export const BLOB_DONE_MS = 2600
/** 不是每次收工都得意——大多数时候安静回闲置。 */
export const BLOB_DONE_CHANCE = 0.45

function moodFromRun(active: boolean, doneUntil: number, now: number): BlobMood {
  const snapshot = getSnapshot()
  const coarse = getCoarse()
  const running = snapshot.toolCalls.filter((tool) => tool.status === 'running')
  return resolveBlobMood({
    active,
    error: Boolean(coarse.streamError),
    contentLen: snapshot.content.length,
    reasoningStreaming: snapshot.reasoningStreaming,
    runningToolNames: running.map(toolName),
    waiting: running.some((tool) => isAskUserToolName(toolName(tool)) || isNativeWaitToolCall(tool)),
    done: now < doneUntil,
  })
}

function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000))
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  if (h > 0) return `${h}h ${m}m ${s}s`
  if (m > 0) return `${m}m ${s}s`
  return `${s}s`
}

function formatTokens(n: number): string {
  if (n >= 10000) return `${Math.round(n / 1000)}k`
  if (n >= 1000) return `${(n / 1000).toFixed(1)}k`
  return `${n}`
}

type TokenEstimateCache = { text: string; cjk: number; tokens: number }
const contentTokenCache: TokenEstimateCache = { text: '', cjk: 0, tokens: 0 }
const reasoningTokenCache: TokenEstimateCache = { text: '', cjk: 0, tokens: 0 }

/** CJK 按 1 字 1 token、其余 4 字符 1 token（与 Rust chunking 的口径一致的粗估）。流式追加时增量扫尾部。 */
function estimateTokensIncremental(text: string, cache: TokenEstimateCache): number {
  if (text === cache.text) return cache.tokens
  let cjk = 0
  let start = 0
  if (cache.text.length > 0 && text.length > cache.text.length && text.startsWith(cache.text)) {
    cjk = cache.cjk
    start = cache.text.length
  }
  for (let i = start; i < text.length; ) {
    const cp = text.codePointAt(i)!
    if (cp > 0x2e7f) cjk++
    i += cp > 0xffff ? 2 : 1
  }
  const tokens = Math.round(cjk + (text.length - cjk) / 4)
  cache.text = text
  cache.cjk = cjk
  cache.tokens = tokens
  return tokens
}

interface StreamStatusLineProps {
  /** 生成中（按检索/干活/说话/思考切脸 + 实时信息）；false = 闲置或出错脸 */
  active: boolean
  conversationId?: string | null
  botId?: string | null
  backgroundWait?: 'subagent' | 'delegation'
  lang?: Lang
}

interface LiveStats {
  elapsedMs: number
  tokens: number
  running: number
  waitingForJobs: boolean
  waitingForWake: boolean
  waitingForSwarmBoard: boolean
  backgroundCommandSummary: string | null
  statusNote: string | null
  retryStatus: ChatRetryStatusPayload | null
  now: number
}

function readLiveStats(now: number): LiveStats {
  const snapshot = getSnapshot()
  const runningTools = snapshot.toolCalls.filter(tool => tool.status === 'running')
  const scheduledWakes = runningTools.filter(antigravitySchedule).length
  const externalWaits = runningTools
    .map(externalBackgroundWaitLabel)
    .filter((item): item is NonNullable<typeof item> => item !== null)
  const swarmWaits = externalWaits.filter(item => item.kind === 'swarm_wait').length
  const waitingForSwarmBoard = swarmWaits > 0
  const runningCmd = externalWaits.find(item => item.kind === 'command')
  const compactSummary = runningCmd?.summary
    ? (runningCmd.summary.length > 64 ? `${runningCmd.summary.slice(0, 63).trimEnd()}…` : runningCmd.summary)
    : null
  return {
    elapsedMs: snapshot.startedAt != null ? now - snapshot.startedAt : 0,
    tokens: estimateTokensIncremental(snapshot.content, contentTokenCache)
      + estimateTokensIncremental(snapshot.reasoning, reasoningTokenCache),
    running: Math.max(0, runningTools.filter(tool => !isNativeWaitToolCall(tool)).length - scheduledWakes - swarmWaits),
    waitingForJobs: runningTools.some(isNativeWaitToolCall),
    waitingForWake: scheduledWakes > 0,
    waitingForSwarmBoard,
    backgroundCommandSummary: compactSummary,
    statusNote: snapshot.statusNote,
    retryStatus: snapshot.retryStatus,
    now,
  }
}

/**
 * 消息流末尾常驻的存在标记（对标 Claude Code 的小星号）：闲置时蓝色墨团眨眼，
 * 生成中按状态切脸（思考 / 检索 / 干活 / 说话 / 等你）+ 「耗时 · N tokens · K running」，
 * 偶尔在末尾自己接一句嘴（blobQuips），收工那两秒得意一下。
 *
 * 实时信息不走 props、不订阅 store（那是每帧一响）：250ms 从 streamingStore 快照
 * 读一次，token 从已流出的正文 + 思维链估算 —— 任何运行时（内置 / 外部 CLI）都有数，
 * 且和 Claude 一样随输出平滑上涨；后端的 live 用量事件太稀（每 planning 轮一次）不用。
 */
export const StreamStatusLine = memo(function StreamStatusLine({ active, conversationId, botId, backgroundWait, lang = 'en' }: StreamStatusLineProps) {
  const { loading } = useConversationTransition()
  const hasStreamError = Boolean(useStreamCoarse().streamError)
  const [stats, setStats] = useState<LiveStats | null>(() => active ? readLiveStats(Date.now()) : null)
  const doneUntilRef = useRef(0)
  const prevActiveRef = useRef(active)
  const [mood, setMood] = useState<BlobMood>(() => moodFromRun(active, 0, Date.now()))

  useEffect(() => {
    // 生成 true→false 且没翻车、没被停：有概率进入「搞定」窗口。
    if (prevActiveRef.current && !active) {
      const coarse = getCoarse()
      const celebrate = !coarse.streamError && !coarse.cancelling && getSnapshot().streamOutcome !== 'cancelled' && Math.random() < BLOB_DONE_CHANCE
      doneUntilRef.current = celebrate ? Date.now() + BLOB_DONE_MS : 0
    }
    prevActiveRef.current = active
    const update = () => {
      const now = Date.now()
      setMood(moodFromRun(active, doneUntilRef.current, now))
      if (!active) {
        setStats(null)
        return
      }
      setStats(readLiveStats(now))
    }
    update()
    // 闲置态不再起 800ms 常驻轮询：streamError 由 useStreamCoarse 边沿驱动，「搞定」窗口由 doneTimer 准时收尾。
    const id = active ? setInterval(update, 250) : null
    const doneLeft = doneUntilRef.current - Date.now()
    const doneTimer = doneLeft > 0 ? window.setTimeout(update, doneLeft + 20) : 0
    return () => {
      if (id !== null) clearInterval(id)
      window.clearTimeout(doneTimer)
    }
  }, [active, hasStreamError])

  const quip = useStatusQuip(mood, lang)
  const liveStats = active ? (stats ?? readLiveStats(Date.now())) : null

  const parts: string[] = []
  if (liveStats) {
    parts.push(formatElapsed(liveStats.elapsedMs))
    if (liveStats.tokens > 0) parts.push(`${formatTokens(liveStats.tokens)} tokens`)
    if (liveStats.running > 0) parts.push(`${liveStats.running} running`)
    if (liveStats.retryStatus) {
      const retry = liveStats.retryStatus
      const seconds = Math.max(0, Math.ceil((retry.retryAtMs - liveStats.now) / 1000))
      parts.push(`${retry.reason} · retry ${retry.attempt}/${retry.maxRetries} · ${seconds > 0 ? `in ${seconds}s` : 'Retrying…'}`)
    } else if (liveStats.statusNote) parts.push(liveStats.statusNote)
    else if (liveStats.waitingForWake) parts.push(i18n[lang].chatWaitingForScheduledWake)
    else if (liveStats.waitingForSwarmBoard) parts.push(i18n[lang].chatWaitingForSwarmBoard)
    else if (liveStats.backgroundCommandSummary) {
      parts.push(`${i18n[lang].chatWaitingForBackgroundCommand} · ${liveStats.backgroundCommandSummary}`)
    }
  }
  // 后端的状态一行字优先，墨团别抢话。
  const showQuip = quip
    && !backgroundWait
    && !liveStats?.statusNote
    && !liveStats?.retryStatus
    && !liveStats?.waitingForJobs
    && !liveStats?.waitingForWake
    && !liveStats?.waitingForSwarmBoard
    && !liveStats?.backgroundCommandSummary

  return (
    // 常驻行切入生成态时不叠 chat-motion-fade-up：已可见节点置 0 透明度再上移 8px 会每次闪烁。
    <div
      className={`flex items-center gap-2.5 py-2${active ? '' : ' kv-stream-status-idle'}`}
    >
      {/* 贴行底：状态说明换成多行时墨墨不随行高居中而上下移动（生成中它固定在底部槽位）。 */}
      <span className="flex self-end">
        <StreamStatusLogo
          mood={backgroundWait || (active && (liveStats?.waitingForWake || liveStats?.waitingForSwarmBoard) && liveStats.running === 0) ? 'wait' : mood}
          paused={loading}
          botId={botId}
          conversationId={conversationId}
        />
      </span>
      {(backgroundWait || (active && liveStats?.waitingForJobs)) && (
        <span className="sr-only" role="status">
          Waiting for task results
          {backgroundWait === 'subagent' && (lang === 'zh' ? ' · Esc 停止等待' : ' · Esc to stop waiting')}
        </span>
      )}
      {(parts.length > 0 || showQuip) && (
        <span className="min-w-0 break-words text-xs tabular-nums text-neutral-500">
          {parts.join(' · ')}
          {showQuip && (
            <span key={quip} className="kv-blob-quip">
              {parts.length > 0 ? ' · ' : ''}
              {quip}
            </span>
          )}
        </span>
      )}
      {conversationId && <IrcStatus key={conversationId} conversationId={conversationId} lang={lang} />}
    </div>
  )
})
