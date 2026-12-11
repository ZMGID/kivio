import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type MouseEvent, type MutableRefObject, type ReactNode } from 'react'
import {
  CheckCircle2,
  ChevronDown,
  ShieldAlert,
  Loader2,
  Plus,
  QrCode,
  RefreshCw,
  ShieldCheck,
  Wifi,
  X,
  XCircle,
} from 'lucide-react'
import { api } from '../../api/tauri'
import type { BotSummary } from '../../api/botContracts'
import {
  IM_PLATFORMS,
  getImPlatformMeta,
  isImSegmentationEnabled,
  isImStreamingEnabled,
  type ImChannelSecrets,
  type ImChannelSummary,
  type ImGroupPolicy,
  type ImPlatform,
  type ImPlatformOptions,
  type ImQrStartResult,
  type ImSessionRouting,
  type ImTestResult,
} from '../../api/imContracts'
import { Button, IconButton } from '../../components/Button'
import type { Lang } from '../../components/i18n'
import { Input, Select, TextArea, Toggle } from '../public/controls'
import { ImPlatformBadge, ImPlatformGlyph } from './ImPlatformIcon'
import { imErrorMessage, needsWechatRescan } from './imStore'
import './im.css'

type QrFlow =
  | { status: 'idle' | 'starting' | 'confirmed' }
  | { status: 'pending' | 'scanned'; code: ImQrStartResult; deadline: number }
  | { status: 'expired'; code: ImQrStartResult }
  | { status: 'error'; code: ImQrStartResult | null; message: string }

const T2I_THRESHOLD = { min: 80, max: 4000, defaultValue: 320 }
const GROUP_CONTEXT_WINDOW = { min: 0, max: 50, defaultValue: 15 }
const RATE_LIMIT = { min: 0, max: 300, defaultValue: 20 }
const SERVER_FIELDS: Partial<Record<ImPlatform, { zhLabel: string; enLabel: string; placeholder: string }>> = {
  onebot: {
    zhLabel: 'OneBot v11 WebSocket 地址',
    enLabel: 'OneBot v11 WebSocket URL',
    placeholder: 'ws://127.0.0.1:3001',
  },
  mattermost: {
    zhLabel: '服务器地址',
    enLabel: 'Server URL',
    placeholder: 'https://chat.example.com',
  },
  matrix: {
    zhLabel: 'Homeserver 地址',
    enLabel: 'Homeserver URL',
    placeholder: 'https://matrix.org',
  },
}

function readImessageService(options?: ImPlatformOptions) {
  return options?.imessageService === 'SMS' ? 'SMS' : 'iMessage'
}

function normalizeNumber(value: string | number | undefined, { min, max, defaultValue }: typeof T2I_THRESHOLD) {
  const number = value === undefined || (typeof value === 'string' && value.trim() === '')
    ? defaultValue
    : Number(value)
  return Number.isFinite(number) ? Math.min(max, Math.max(min, Math.trunc(number))) : defaultValue
}

function interactionDraft(options: ImPlatformOptions = {}) {
  return {
    conversationalStyle: options.conversationalStyle ?? true,
    segmentedReply: options.segmentedReply ?? undefined,
    debounceMs: options.debounceMs ?? 1500,
    realtimeSegmenting: options.realtimeSegmenting ?? true,
    stripTrailingPeriod: options.stripTrailingPeriod,
    preAckEmoji: options.preAckEmoji ?? true,
    showToolStatus: options.showToolStatus ?? true,
    t2iMode: options.t2iMode ?? 'auto',
    t2iWordThreshold: String(normalizeNumber(options.t2iWordThreshold, T2I_THRESHOLD)),
    groupContextWindow: String(normalizeNumber(options.groupContextWindow, GROUP_CONTEXT_WINDOW)),
    wakePrefix: options.wakePrefix ?? '',
    ignoreAtAll: options.ignoreAtAll ?? true,
    rateLimitPerMin: String(normalizeNumber(options.rateLimitPerMin, RATE_LIMIT)),
    blockedSenders: options.blockedSenders?.join('\n') ?? '',
    sttEnabled: options.sttEnabled ?? true,
    sttModel: options.sttModel ?? '',
  }
}

function stopQrPolling(generation: MutableRefObject<number>, timer: MutableRefObject<number | undefined>) {
  window.clearTimeout(timer.current)
  timer.current = undefined
  return ++generation.current
}

function mergeSenderTokens(senders: string[], raw: string): string[] {
  const next = [...senders]
  for (const token of raw.trim().split(/[,，\s]+/)) {
    if (token && !next.some((existing) => existing.toLowerCase() === token.toLowerCase())) {
      next.push(token)
    }
  }
  return next
}

function isBackdrop(event: MouseEvent<HTMLDialogElement>) {
  if (event.target !== event.currentTarget) return false
  const { left, right, top, bottom } = event.currentTarget.getBoundingClientRect()
  return event.clientX < left || event.clientX > right || event.clientY < top || event.clientY > bottom
}

function CredentialInput({
  id, label, placeholder, value, onChange, secret = false, required,
}: {
  id: string
  label: string
  placeholder: string
  value: string
  onChange: (value: string) => void
  secret?: boolean
  required?: boolean
}) {
  return (
    <div className="min-w-0 space-y-1">
      <label htmlFor={id} className="text-[12px] font-medium">{label}</label>
      <Input
        id={id}
        type={secret ? 'password' : 'text'}
        value={value}
        onChange={onChange}
        placeholder={placeholder}
        required={required}
        autoComplete="off"
        spellCheck={false}
        mono
      />
    </div>
  )
}

function SettingRow({ title, hint, children }: { title: ReactNode; hint: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-3">
      <div className="min-w-0">
        <div className="font-medium text-[var(--text)]">{title}</div>
        <p className="m-0 mt-0.5 text-[11px] text-[var(--text-muted)]">{hint}</p>
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  )
}

function NumberSetting({ label, hint, value, range, onChange }: {
  label: string
  hint: string
  value: string
  range: typeof T2I_THRESHOLD
  onChange: (value: string) => void
}) {
  const id = useId()
  return (
    <SettingRow title={<label htmlFor={id}>{label}</label>} hint={<span id={id + '-hint'}>{hint}</span>}>
      <div className="w-20">
        <Input
          id={id}
          aria-describedby={id + '-hint'}
          type="number"
          min={range.min}
          max={range.max}
          step={1}
          value={value}
          onChange={onChange}
          onBlur={() => onChange(String(normalizeNumber(value, range)))}
        />
      </div>
    </SettingRow>
  )
}

export function ImChannelModal({
  open,
  lang,
  bots,
  editing,
  defaultBotId,
  defaultPlatform = 'feishu',
  onClose,
}: {
  open: boolean
  lang: Lang
  bots: BotSummary[]
  editing?: ImChannelSummary | null
  defaultBotId?: string
  defaultPlatform?: ImPlatform
  onClose: () => void
}) {
  const zh = lang === 'zh'
  const isEditing = Boolean(editing)
  const editingId = editing?.id
  const editingRef = useRef(editing)
  const dialogRef = useRef<HTMLDialogElement>(null)
  const backdropPointerDownRef = useRef(false)
  const formGenRef = useRef(0)
  const fieldId = useId()

  const [platform, setPlatform] = useState<ImPlatform>(editing?.platform ?? defaultPlatform)
  const [botId, setBotId] = useState<string>(editing?.botId ?? defaultBotId ?? '')
  const [displayName, setDisplayName] = useState<string>(editing?.displayName ?? '')
  const [enabled, setEnabled] = useState<boolean>(editing?.enabled ?? true)
  const [sessionRouting, setSessionRouting] = useState<ImSessionRouting>(
    editing?.sessionRouting ?? 'smart',
  )
  const [groupPolicy, setGroupPolicy] = useState<ImGroupPolicy>(
    editing?.groupPolicy ?? 'mention_only',
  )
  const [requirePairing, setRequirePairing] = useState<boolean>(editing?.requirePairing ?? true)
  const [streamReply, setStreamReply] = useState<boolean>(editing?.streamReply ?? true)
  const [interaction, setInteraction] = useState(() => interactionDraft(editing?.platformOptions))
  const updateInteraction = (patch: Partial<typeof interaction>) => {
    setInteraction((current) => ({ ...current, ...patch }))
  }
  const [proactivePushPreference, setProactivePush] = useState<boolean | null>(editing?.proactivePush ?? null)
  const [proactiveChatId, setProactiveChatId] = useState<string>(editing?.proactiveChatId ?? '')
  const [allowedSenders, setAllowedSenders] = useState<string[]>(editing?.allowedSenders ?? [])
  const allowedSendersRef = useRef(allowedSenders)
  const autoWechatOwnerRef = useRef<string>()
  const [senderInput, setSenderInput] = useState<string>('')

  const [botToken, setBotToken] = useState('')
  const [appToken, setAppToken] = useState('')
  const [serverUrl, setServerUrl] = useState(editing?.platformOptions.serverUrl ?? '')
  const [imessageDbPath, setImessageDbPath] = useState(editing?.platformOptions.imessageDbPath ?? '')
  const [imessageService, setImessageService] = useState(() => readImessageService(editing?.platformOptions))
  const [appId, setAppId] = useState('')
  const [appSecret, setAppSecret] = useState('')
  const [wecomBotId, setWecomBotId] = useState('')
  const [wecomSecret, setWecomSecret] = useState('')
  const [wechatSecrets, setWechatSecrets] = useState<ImChannelSecrets>({})

  const [feishuDomain, setFeishuDomain] = useState<'feishu' | 'lark'>(
    editing?.platformOptions?.feishuDomain === 'lark' ? 'lark' : 'feishu',
  )
  const [qqSandbox, setQqSandbox] = useState<boolean>(
    Boolean(editing?.platformOptions?.qqSandbox),
  )
  const [qqMarkdown, setQqMarkdown] = useState(editing?.platformOptions.qqMarkdown !== false)
  const [wechatOptions, setWechatOptions] = useState<ImPlatformOptions>(
    editing?.platformOptions ?? {},
  )

  const [qr, setQr] = useState<QrFlow>({ status: 'idle' })
  const [qrRemaining, setQrRemaining] = useState(0)
  const [qrLinkCopied, setQrLinkCopied] = useState(false)
  const qrGenRef = useRef(0)
  const qrTimerRef = useRef<number>()
  const qrStageRef = useRef<HTMLDivElement>(null)

  const [testing, setTesting] = useState(false)
  const [testResult, setTestResult] = useState<ImTestResult | null>(null)
  const [saving, setSaving] = useState(false)

  const [formError, setFormError] = useState<string | null>(null)

  const invalidateForm = useCallback(() => {
    formGenRef.current++
  }, [])

  const resetQr = () => {
    stopQrPolling(qrGenRef, qrTimerRef)
    setQr({ status: 'idle' })
    setQrLinkCopied(false)
  }

  useLayoutEffect(() => {
    const node = dialogRef.current
    if (!open || !node) return
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null
    if (!node.open) node.showModal()
    return () => {
      stopQrPolling(qrGenRef, qrTimerRef)
      invalidateForm()
      if (node.open) node.close()
      if (previous?.isConnected) previous.focus()
    }
  }, [open, invalidateForm])

  useLayoutEffect(() => {
    editingRef.current = editing
  }, [editing])

  useLayoutEffect(() => {
    if (!open) return
    const channel = editingRef.current
    const nextPlatform = channel?.platform ?? defaultPlatform
    setPlatform(nextPlatform)
    setBotId(channel?.botId ?? defaultBotId ?? '')
    setDisplayName(channel?.displayName ?? '')
    setEnabled(channel?.enabled ?? true)
    setSessionRouting(channel?.sessionRouting ?? 'smart')
    setGroupPolicy(channel?.groupPolicy ?? 'mention_only')
    setRequirePairing(channel?.requirePairing ?? true)
    setStreamReply(channel?.streamReply ?? true)
    setInteraction(interactionDraft(channel?.platformOptions))
    setProactivePush(channel?.proactivePush ?? null)
    setProactiveChatId(channel?.proactiveChatId ?? '')
    setAllowedSenders(channel?.allowedSenders ?? [])
    autoWechatOwnerRef.current = undefined
    setSenderInput('')
    setBotToken('')
    setAppToken('')
    setServerUrl(channel?.platformOptions.serverUrl ?? '')
    setImessageDbPath(channel?.platformOptions.imessageDbPath ?? '')
    setImessageService(readImessageService(channel?.platformOptions))
    setAppId('')
    setAppSecret('')
    setWecomBotId('')
    setWecomSecret('')
    setWechatSecrets({})
    setFeishuDomain(channel?.platformOptions.feishuDomain === 'lark' ? 'lark' : 'feishu')
    setQqSandbox(Boolean(channel?.platformOptions.qqSandbox))
    setQqMarkdown(channel?.platformOptions.qqMarkdown !== false)
    setWechatOptions(channel?.platformOptions ?? {})
    formGenRef.current++
    setSaving(false)
    setTesting(false)
    setTestResult(null)
    setFormError(null)
    stopQrPolling(qrGenRef, qrTimerRef)
    setQr({ status: 'idle' })
    setQrLinkCopied(false)
  }, [open, editingId, defaultBotId, defaultPlatform])

  useLayoutEffect(() => {
    allowedSendersRef.current = allowedSenders
  }, [allowedSenders])

  useEffect(() => {
    if (open && bots.length > 0) setBotId((current) => current || bots[0].id)
  }, [open, bots])

  useEffect(() => {
    if (!open || qr.status !== 'pending') return
    const stage = qrStageRef.current
    if (stage && typeof stage.scrollIntoView === 'function') {
      stage.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
    }
  }, [open, qr.status])

  const qrDeadline = 'deadline' in qr ? qr.deadline : 0
  const qrActive = open && qrDeadline > 0
  useEffect(() => {
    if (!qrActive) return
    const updateRemaining = () => setQrRemaining(Math.max(0, Math.ceil((qrDeadline - Date.now()) / 1000)))
    updateRemaining()
    const timer = window.setInterval(updateRemaining, 1000)
    return () => window.clearInterval(timer)
  }, [qrActive, qrDeadline])

  const handleClose = () => {
    stopQrPolling(qrGenRef, qrTimerRef)
    formGenRef.current++
    onClose()
  }

  const addSenderTokens = (raw: string) => {
    if (!raw.trim()) return
    setAllowedSenders((prev) => mergeSenderTokens(prev, raw))
    setSenderInput('')
  }

  const handleStartQr = async () => {
    const generation = stopQrPolling(qrGenRef, qrTimerRef)
    setQr({ status: 'starting' })
    setQrLinkCopied(false)
    setFormError(null)
    setTestResult(null)
    try {
      const started = platform === 'wechat'
        ? await api.imStartWechatQr(wechatOptions)
        : platform === 'qq'
          ? await api.imStartQqQr()
          : await api.imStartFeishuQr({ feishuDomain })
      if (qrGenRef.current !== generation) return

      const deadline = Date.now() + started.expiresInSecs * 1000
      setQrRemaining(started.expiresInSecs)
      setQr({ status: 'pending', code: started, deadline })

      const poll = async () => {
        if (qrGenRef.current !== generation) return
        try {
          const polled = platform === 'wechat'
            ? await api.imPollWechatQr(started.sessionId)
            : platform === 'qq'
              ? await api.imPollQqQr(started.sessionId)
              : await api.imPollFeishuQr(started.sessionId)
          if (qrGenRef.current !== generation) return
          if (polled.status === 'confirmed') {
            setQr({ status: 'confirmed' })
            setFormError(null)
            setTestResult(null)
            if (platform === 'wechat' && polled.secrets) {
              setWechatSecrets(polled.secrets)
              if (polled.platformOptions) setWechatOptions(polled.platformOptions)
              const ownerId = polled.platformOptions?.wechatOwnerUserId?.trim()
              if (ownerId) {
                const previousAutoOwner = autoWechatOwnerRef.current
                const senders = allowedSendersRef.current.filter((id) => id !== previousAutoOwner)
                const nextSenders = mergeSenderTokens(senders, ownerId)
                if (!isEditing) {
                  autoWechatOwnerRef.current = nextSenders.length > senders.length ? ownerId : undefined
                }
                setAllowedSenders(nextSenders)
              }
            } else if ((platform === 'feishu' || platform === 'qq') && polled.secrets) {
              if (polled.secrets.appId) setAppId(polled.secrets.appId)
              if (polled.secrets.appSecret) setAppSecret(polled.secrets.appSecret)
            }
            const suggestedName = polled.suggestedName
            if (suggestedName) setDisplayName((prev) => prev.trim() ? prev : suggestedName)
            return
          }
          if (polled.status === 'error') {
            setQr({
              status: 'error',
              code: started,
              message: polled.message || (zh ? '无法检查扫码状态' : 'Could not check scan status'),
            })
            return
          }
          if (polled.status === 'expired' || Date.now() >= deadline) {
            setQr({ status: 'expired', code: started })
            return
          }
          setQr({ status: polled.status === 'scanned' ? 'scanned' : 'pending', code: started, deadline })
          qrTimerRef.current = window.setTimeout(() => void poll(), 2200)
        } catch (err) {
          if (qrGenRef.current !== generation) return
          setQr({ status: 'error', code: started, message: imErrorMessage(err, zh) })
        }
      }

      qrTimerRef.current = window.setTimeout(() => void poll(), 2200)
    } catch (err) {
      if (qrGenRef.current !== generation) return
      const message = imErrorMessage(err, zh)
      setQr({ status: 'error', code: null, message })
      setFormError(message)
    }
  }

  if (!open) return null

  const meta = getImPlatformMeta(platform)
  const segmentedReply = isImSegmentationEnabled(platform, interaction.segmentedReply)
  const stripTrailingPeriod = interaction.stripTrailingPeriod
    ?? (platform === 'wechat' || platform === 'qq' || platform === 'onebot' || platform === 'imessage')
  const streamingEnabled = isImStreamingEnabled(meta, streamReply, qqMarkdown)
  let segmentationHint: string | undefined
  if (segmentedReply && streamingEnabled) {
    segmentationHint = platform === 'qq'
      ? (zh ? '当前 QQ 私聊已开启实时流式，本选项在 QQ 群聊或流式不可用时生效。'
        : 'QQ DMs use streaming; segmented bubbles apply to QQ groups or fallback.')
      : (zh ? '当前已开启实时流式回复，关闭流式或降级发送时生效。'
        : 'Active when streaming replies are disabled or unavailable.')
  }
  const proactivePush = meta.supportsProactivePush && (proactivePushPreference ?? true)
  const rescanWechat = editing && needsWechatRescan(editing) && !wechatSecrets.wechatBotToken
  const qrCode = 'code' in qr ? qr.code : null
  const qrLoading = qr.status === 'starting'
  const qrFailed = qr.status === 'expired' || qr.status === 'error'
  const connectionInUse = editing?.health.status === 'connected' && (platform === 'wechat' || platform === 'wecom')
  const refreshQrLabel = zh ? '刷新二维码' : 'Refresh QR'
  const saveLabel = isEditing ? (zh ? '保存配置' : 'Save Configuration') : (zh ? '创建渠道' : 'Create Channel')
  const hasSavedCredentials = meta.requiresSecrets !== false && Boolean(editing?.hasCredentials)
  const savedPlaceholder = hasSavedCredentials
    ? (zh ? '已保存，留空保持不变' : 'Saved, leave blank to keep')
    : undefined
  const sttLabel = zh ? '语音消息自动转文字（STT）' : 'Transcribe incoming voice messages (STT)'
  const serverField = SERVER_FIELDS[platform]
  const requiresNewToken = meta.requiresSecrets !== false && !hasSavedCredentials
    && (platform === 'slack' || platform === 'kook' || Boolean(serverField))
  const hasBotTokenField = Boolean(serverField) || platform === 'slack' || platform === 'kook'
    || platform === 'telegram' || platform === 'discord'
  let botTokenLabel = 'Bot Token'
  if (platform === 'slack') botTokenLabel = 'Bot Token (xoxb-...)'
  if (platform === 'matrix') botTokenLabel = 'Access Token'
  if (platform === 'onebot') botTokenLabel = zh ? 'Access Token（可选）' : 'Access Token (Optional)'
  let botTokenPlaceholder = savedPlaceholder ?? botTokenLabel
  if (platform === 'telegram' && !savedPlaceholder) botTokenPlaceholder = 'Bot Token (123456:ABC-DEF...)'
  if (platform === 'onebot' && isEditing) {
    botTokenPlaceholder = zh ? '留空保持当前设置' : 'Leave blank to keep current settings'
  }
  const appTokenLabel = 'App-Level Token (xapp-...)'

  const connectionError = (secrets: ImChannelSecrets) => {
    if (serverField) {
      const protocols = platform === 'onebot' ? ['ws:', 'wss:'] : ['http:', 'https:']
      let protocol: string | undefined
      try {
        protocol = new URL(serverUrl.trim()).protocol
      } catch {
        // Invalid or missing URLs use the same field guidance.
      }
      if (!protocol || !protocols.includes(protocol)) {
        const schemes = protocols.map((scheme) => scheme + '//').join(' / ')
        return zh ? `请输入有效的${serverField.zhLabel}（${schemes}）。`
          : `Enter a valid ${serverField.enLabel} (${schemes}).`
      }
    }
    if (requiresNewToken) {
      const missingToken = !secrets.botToken ? botTokenLabel
        : platform === 'slack' && !secrets.appToken ? appTokenLabel : null
      if (missingToken) return zh ? `请输入 ${missingToken}。` : `Enter your ${missingToken}.`
    }
    return null
  }

  const buildSecrets = (): ImChannelSecrets => {
    switch (platform) {
      case 'telegram':
      case 'discord':
      case 'onebot':
      case 'kook':
      case 'mattermost':
      case 'matrix':
        return botToken.trim() ? { botToken: botToken.trim() } : {}
      case 'slack':
        return {
          ...(botToken.trim() ? { botToken: botToken.trim() } : {}),
          ...(appToken.trim() ? { appToken: appToken.trim() } : {}),
        }
      case 'imessage':
        return {}
      case 'feishu':
      case 'qq':
      case 'dingtalk':
        return {
          ...(appId.trim() ? { appId: appId.trim() } : {}),
          ...(appSecret.trim() ? { appSecret: appSecret.trim() } : {}),
        }
      case 'wecom':
        return {
          ...(wecomBotId.trim() ? { botId: wecomBotId.trim() } : {}),
          ...(wecomSecret.trim() ? { secret: wecomSecret.trim() } : {}),
        }
      case 'wechat':
        return wechatSecrets
    }
  }

  const buildOptions = (): ImPlatformOptions => {
    const conversationOptions: ImPlatformOptions = {
      ...interaction,
      segmentedReply,
      stripTrailingPeriod,
      t2iWordThreshold: normalizeNumber(interaction.t2iWordThreshold, T2I_THRESHOLD),
      groupContextWindow: normalizeNumber(interaction.groupContextWindow, GROUP_CONTEXT_WINDOW),
      wakePrefix: interaction.wakePrefix.trim() || undefined,
      rateLimitPerMin: normalizeNumber(interaction.rateLimitPerMin, RATE_LIMIT),
      blockedSenders: mergeSenderTokens([], interaction.blockedSenders),
      sttModel: interaction.sttModel.trim() || undefined,
    }
    if (platform === 'feishu') return { ...conversationOptions, feishuDomain }
    if (platform === 'qq') return { ...conversationOptions, qqSandbox, qqMarkdown }
    if (platform === 'wechat') {
      const { wechatBaseUrl, wechatBotId, wechatOwnerUserId } = wechatOptions
      return { ...conversationOptions, wechatBaseUrl, wechatBotId, wechatOwnerUserId }
    }
    if (serverField) return { ...conversationOptions, serverUrl: serverUrl.trim() }
    if (platform === 'imessage') {
      return { ...conversationOptions, imessageService, imessageDbPath: imessageDbPath.trim() || undefined }
    }
    return conversationOptions
  }

  const handleTest = async () => {
    if (testing) return
    const secrets = buildSecrets()
    const error = connectionError(secrets)
    setFormError(null)
    if (error) {
      setTestResult({ ok: false, message: error })
      return
    }
    const generation = formGenRef.current
    setTesting(true)
    setTestResult(null)
    try {
      const result = await api.imTestChannel({
        channelId: editing?.id,
        platform,
        secrets,
        platformOptions: buildOptions(),
      })
      if (formGenRef.current === generation) setTestResult(result)
    } catch (err) {
      if (formGenRef.current === generation) setTestResult({ ok: false, message: imErrorMessage(err, zh) })
    } finally {
      if (formGenRef.current === generation) setTesting(false)
    }
  }

  const handleSave = async () => {
    if (saving) return
    if (!botId) {
      setFormError(zh ? '请先选择一个目标 Bot' : 'Please select a target Bot')
      return
    }
    if (platform === 'wechat' && !wechatSecrets.wechatBotToken && !editing?.hasCredentials) {
      setFormError(zh ? '请先通过微信扫码确认登录' : 'Scan the QR code and confirm login in WeChat first')
      return
    }
    const secrets = buildSecrets()
    const error = connectionError(secrets)
    if (error) {
      setFormError(error)
      return
    }
    const generation = formGenRef.current
    const config = {
      botId,
      enabled,
      sessionRouting,
      groupPolicy: meta.supportsGroups ? groupPolicy : 'disabled' as const,
      allowedSenders: mergeSenderTokens(allowedSenders, senderInput),
      requirePairing,
      streamReply,
      proactivePush,
      proactiveChatId: (meta.supportsProactivePush && proactiveChatId.trim()) || null,
      platformOptions: buildOptions(),
    }
    setFormError(null)
    setSaving(true)
    try {
      if (editing) {
        await api.imUpdateChannel(editing.id, {
          ...config,
          displayName: displayName.trim() || undefined,
          secrets: Object.keys(secrets).length > 0 ? secrets : undefined,
        })
      } else {
        await api.imCreateChannel({ ...config, platform, displayName: displayName.trim(), secrets })
      }
      if (formGenRef.current === generation) handleClose()
    } catch (err) {
      if (formGenRef.current === generation) setFormError(imErrorMessage(err, zh))
    } finally {
      if (formGenRef.current === generation) setSaving(false)
    }
  }

  const botOptions = bots.map((b) => ({
    value: b.id,
    label: `${b.name}${b.paused ? (zh ? '（已暂停）' : ' (Paused)') : ''}`,
  }))
  if (editing && !botOptions.some((option) => option.value === editing.botId)) {
    botOptions.unshift({ value: editing.botId, label: editing.botName || editing.botId })
  }

  return (
    <dialog
      ref={dialogRef}
      className="kv-modal kv-im-modal"
      data-im-platform={platform}
      aria-modal="true"
      aria-label={isEditing ? (zh ? '编辑消息渠道' : 'Edit IM Channel') : zh ? '接入外部消息渠道' : 'Connect IM Channel'}
      onCancel={(e) => {
        e.preventDefault()
        handleClose()
      }}
      onPointerDown={(event) => {
        backdropPointerDownRef.current = isBackdrop(event)
      }}
      onClick={(event) => {
        if (backdropPointerDownRef.current && isBackdrop(event)) handleClose()
        backdropPointerDownRef.current = false
      }}
      onKeyDown={(e) => {
        e.stopPropagation()
        if (!e.defaultPrevented && (e.metaKey || e.ctrlKey) && e.key === 'Enter') {
          e.preventDefault()
          void handleSave()
        }
      }}
    >
      {/* Header */}
      <div className="kv-im-modal-header">
        <div className="flex min-w-0 items-center gap-3">
          <ImPlatformBadge platform={platform} size="md" />
          <div className="min-w-0">
            <h2 className="m-0 truncate text-[15.5px] font-semibold tracking-tight text-[var(--text)]">
              {isEditing
                ? zh
                  ? `配置渠道 · ${meta.zhName}`
                  : `Configure · ${meta.enName}`
                : zh
                  ? '接入外部消息渠道'
                  : 'Connect IM Channel'}
            </h2>
            <p className="m-0 mt-0.5 text-[11.5px] text-[var(--text-muted)]">
              {zh
                ? '免公网 IP 出站直连，凭据仅保存于本机应用私有目录。'
                : 'Outbound-only connection. Credentials stay strictly in local private storage.'}
            </p>
          </div>
        </div>
        <IconButton size="sm" variant="ghost" label={zh ? '关闭' : 'Close'} onClick={handleClose}>
          <X size={15} />
        </IconButton>
      </div>

      {/* Scrollable Body */}
      <div className="custom-scrollbar kv-im-modal-body space-y-4">
        <div className="space-y-2.5">
          {!isEditing && (
            <div className="kv-im-platform-grid">
              {IM_PLATFORMS.map((p) => {
                const selected = p.id === platform
                return (
                  <button
                    key={p.id}
                    type="button"
                    aria-pressed={selected}
                    className="kv-im-platform-option"
                    data-im-platform={p.id}
                    disabled={saving}
                    onClick={() => {
                      if (p.id === platform) return
                      if (platform === 'feishu' || platform === 'qq' || platform === 'dingtalk') {
                        setAppId('')
                        setAppSecret('')
                      }
                      setBotToken('')
                      setAppToken('')
                      setServerUrl('')
                      setImessageDbPath('')
                      setImessageService('iMessage')
                      if (platform === 'wechat' && autoWechatOwnerRef.current) {
                        const ownerId = autoWechatOwnerRef.current
                        autoWechatOwnerRef.current = undefined
                        setAllowedSenders((current) => current.filter((id) => id !== ownerId))
                      }
                      formGenRef.current++
                      setPlatform(p.id)
                      resetQr()
                      setTesting(false)
                      setTestResult(null)
                      setFormError(null)
                    }}
                  >
                    {selected && <span className="kv-im-platform-option-dot" aria-hidden="true" />}
                    <ImPlatformGlyph platform={p.id} size={22} />
                    <span className="text-[11.5px] font-semibold tracking-tight">
                      {zh ? p.shortTag : p.enShortTag ?? p.enName.split(' ')[0]}
                    </span>
                  </button>
                )
              })}
            </div>
          )}
          <div className="kv-im-guide-box">
            {meta.macOnly && <ShieldAlert size={14} className="mt-0.5 shrink-0" aria-hidden="true" />}
            <span>{zh ? meta.zhGuide : meta.enGuide}</span>
          </div>
        </div>

        <div className="kv-im-section-card grid grid-cols-2 gap-3">
          <div className="space-y-1">
            <div className="text-[12px] font-medium text-[var(--text)]">
              {zh ? '归属 Bot（数字员工）' : 'Assigned Bot'}
            </div>
            <Select
              ariaLabel={zh ? '归属 Bot' : 'Assigned Bot'}
              value={botId}
              onChange={setBotId}
              options={botOptions}
              placeholder={zh ? '选择一个 Bot' : 'Select a Bot'}
            />
          </div>
          <div className="space-y-1">
            <label htmlFor={fieldId + '-name'} className="text-[12px] font-medium text-[var(--text)]">
              {zh ? '渠道名称（可选）' : 'Channel Name (Optional)'}
            </label>
            <Input
              id={fieldId + '-name'}
              value={displayName}
              onChange={setDisplayName}
              placeholder={zh ? `例如：${meta.shortTag} · 主力助理` : `e.g. ${meta.enName}`}
            />
          </div>
        </div>

        <div className="kv-im-section-card space-y-3">
          <div className="flex items-center justify-between gap-2">
            <span className="inline-flex items-center gap-1.5 text-[12px] font-semibold text-[var(--text)]">
              <ShieldCheck size={13.5} className="text-[var(--accent)]" />
              <span>{meta.requiresSecrets === false
                ? (zh ? '连接设置' : 'Connection Settings')
                : (zh ? '平台凭据' : 'Credentials')}</span>
            </span>
            {platform !== 'wechat' && hasSavedCredentials && (
              <span className="kv-im-pill">
                {zh ? '已保存于本机 · 留空保持不变' : 'Saved locally · leave blank to keep'}
              </span>
            )}
          </div>

          {platform === 'feishu' && (
            <div className="space-y-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="flex-1">
                  <Select
                    ariaLabel={zh ? '服务区域' : 'Region'}
                    value={feishuDomain}
                    onChange={(value) => {
                    const domain = value === 'lark' ? 'lark' : 'feishu'
                    if (domain === feishuDomain) return
                    setFeishuDomain(domain)
                    resetQr()
                  }}
                    options={[
                      { value: 'feishu', label: zh ? '中国版飞书（open.feishu.cn）' : 'Feishu China' },
                      { value: 'lark', label: zh ? '海外版 Lark（open.larksuite.com）' : 'Lark Global' },
                    ]}
                  />
                </div>
                <Button
                  size="sm"
                  variant="default"
                  disabled={qrLoading}
                  onClick={() => void handleStartQr()}
                >
                  {qrLoading ? <Loader2 size={12.5} className="animate-spin" /> : <QrCode size={12.5} />}
                  <span>{qr.status !== 'idle' ? refreshQrLabel : zh ? '一键扫码建应用' : 'QR Auto-Setup'}</span>
                </Button>
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <CredentialInput
                  id={fieldId + '-app-id'}
                  label="App ID"
                  value={appId}
                  onChange={setAppId}
                  placeholder={savedPlaceholder ?? 'App ID (cli_...)'}
                />
                <CredentialInput
                  id={fieldId + '-app-secret'}
                  label="App Secret"
                  value={appSecret}
                  onChange={setAppSecret}
                  placeholder={savedPlaceholder ?? 'App Secret'}
                  secret
                />
              </div>
            </div>
          )}

          {platform === 'wecom' && (
            <div className="grid grid-cols-2 gap-2.5">
              <CredentialInput
                id={fieldId + '-wecom-bot-id'}
                label="Bot ID"
                value={wecomBotId}
                onChange={setWecomBotId}
                placeholder={savedPlaceholder ?? 'Bot ID (aibv...)'}
              />
              <CredentialInput
                id={fieldId + '-wecom-secret'}
                label="Secret"
                value={wecomSecret}
                onChange={setWecomSecret}
                placeholder={savedPlaceholder ?? 'Secret'}
                secret
              />
            </div>
          )}

          {platform === 'wechat' && (
            <div className="space-y-2">
              {rescanWechat && (
                <div className="kv-im-pairing-panel flex items-start gap-2 text-[12px] text-warning">
                  <ShieldAlert size={15} className="mt-0.5 shrink-0" />
                  <div className="min-w-0 break-words">
                    <p className="m-0 font-semibold">
                      {zh ? '请重新扫码登录微信' : 'Scan again to sign in to WeChat'}
                    </p>
                    {editing.health.lastError && <p className="m-0 mt-1">{editing.health.lastError}</p>}
                  </div>
                </div>
              )}
              <div className="flex items-center justify-between gap-2">
                {!rescanWechat && (
                  <span className="text-[12px] text-[var(--text-muted)]">
                    {wechatSecrets.wechatBotToken || editing?.hasCredentials
                      ? zh ? '已获取微信登录凭证' : 'WeChat iLink token ready'
                      : zh ? '用手机微信扫描二维码并确认登录' : 'Scan the QR code and confirm in WeChat'}
                  </span>
                )}
                <Button size="sm" variant="primary" disabled={qrLoading} onClick={() => void handleStartQr()}>
                  {qrLoading ? <Loader2 size={12.5} className="animate-spin" /> : <QrCode size={12.5} />}
                  <span>
                    {qr.status !== 'idle' ? refreshQrLabel
                      : rescanWechat ? (zh ? '重新扫码' : 'Scan again')
                        : (zh ? '生成微信二维码' : 'Generate QR')}
                  </span>
                </Button>
              </div>
            </div>
          )}

          {platform === 'qq' && (
            <div className="space-y-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[12px] text-[var(--text-muted)]">
                  {zh ? '用手机 QQ 扫码快速创建/绑定机器人并自动回填凭证，或手动填写' : 'Scan with mobile QQ to auto-fill credentials, or enter manually'}
                </span>
                <Button
                  size="sm"
                  variant="primary"
                  disabled={qrLoading}
                  onClick={() => void handleStartQr()}
                >
                  {qrLoading ? <Loader2 size={12.5} className="animate-spin" /> : <QrCode size={12.5} />}
                  <span>{qr.status !== 'idle' ? refreshQrLabel : zh ? '一键扫码绑定' : 'QR Bind'}</span>
                </Button>
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <CredentialInput
                  id={fieldId + '-app-id'}
                  label="App ID"
                  value={appId}
                  onChange={setAppId}
                  placeholder={savedPlaceholder ?? 'QQ Bot App ID'}
                />
                <CredentialInput
                  id={fieldId + '-app-secret'}
                  label="App Secret"
                  value={appSecret}
                  onChange={setAppSecret}
                  placeholder={savedPlaceholder ?? 'App Secret'}
                  secret
                />
              </div>
              <SettingRow
                title={zh ? '使用沙箱环境' : 'Sandbox mode'}
                hint={zh ? '使用 QQ 开放平台沙箱环境（上线前推荐开启）。' : 'Use the QQ Open Platform sandbox before going live.'}
              >
                <Toggle
                  ariaLabel={zh ? '使用沙箱环境' : 'Sandbox mode'}
                  checked={qqSandbox}
                  onChange={setQqSandbox}
                />
              </SettingRow>
            </div>
          )}

          {platform === 'dingtalk' && (
            <div className="grid grid-cols-2 gap-2.5">
              <CredentialInput
                id={fieldId + '-app-id'}
                label="Client ID (AppKey)"
                value={appId}
                onChange={setAppId}
                placeholder={savedPlaceholder ?? 'Client ID'}
              />
              <CredentialInput
                id={fieldId + '-app-secret'}
                label="Client Secret (AppSecret)"
                value={appSecret}
                onChange={setAppSecret}
                placeholder={savedPlaceholder ?? 'Client Secret'}
                secret
              />
            </div>
          )}

          {serverField && (
            <CredentialInput
              id={fieldId + '-server-url'}
              label={zh ? serverField.zhLabel : serverField.enLabel}
              value={serverUrl}
              onChange={setServerUrl}
              placeholder={serverField.placeholder}
              required
            />
          )}

          {hasBotTokenField && (
            <CredentialInput
              id={fieldId + '-bot-token'}
              label={botTokenLabel}
              value={botToken}
              onChange={setBotToken}
              placeholder={botTokenPlaceholder}
              required={requiresNewToken}
              secret
            />
          )}

          {platform === 'slack' && (
            <CredentialInput
              id={fieldId + '-app-token'}
              label={appTokenLabel}
              value={appToken}
              onChange={setAppToken}
              placeholder={savedPlaceholder ?? 'xapp-...'}
              required={requiresNewToken}
              secret
            />
          )}

          {platform === 'imessage' && (
            <div className="flex flex-wrap gap-2.5">
              <div className="min-w-0 flex-[1_1_9rem] space-y-1">
                <div className="text-[12px] font-medium">{zh ? '发送服务' : 'Send Service'}</div>
                <Select
                  ariaLabel={zh ? '发送服务' : 'Send Service'}
                  value={imessageService}
                  onChange={(value) => {
                    if (value === 'iMessage' || value === 'SMS') setImessageService(value)
                  }}
                  options={[
                    { value: 'iMessage', label: 'iMessage' },
                    { value: 'SMS', label: 'SMS' },
                  ]}
                />
              </div>
              <div className="min-w-0 flex-[2_1_14rem]">
                <CredentialInput
                  id={fieldId + '-imessage-db-path'}
                  label={zh ? 'chat.db 路径（可选）' : 'chat.db Path (Optional)'}
                  value={imessageDbPath}
                  onChange={setImessageDbPath}
                  placeholder="~/Library/Messages/chat.db"
                />
              </div>
            </div>
          )}

          {qrCode && (
            <div ref={qrStageRef} className="kv-im-qr-stage">
              <div className="relative">
                <div
                  className={`kv-im-qr-frame${qrFailed ? ' opacity-25' : ''}`}
                  aria-hidden={qrFailed || undefined}
                  dangerouslySetInnerHTML={{ __html: qrCode.qrSvg }}
                />
                {qrFailed && (
                  <div className="absolute inset-0 grid place-items-center">
                    <Button size="sm" variant="primary" onClick={() => void handleStartQr()}>
                      <RefreshCw size={13} />
                      {refreshQrLabel}
                    </Button>
                  </div>
                )}
              </div>
              <div className={`flex min-w-0 items-start gap-1.5 text-[12px] font-medium ${qrFailed ? 'text-danger' : ''}`}>
                {qrFailed
                  ? <XCircle size={14} className="mt-0.5 shrink-0" />
                  : <Loader2 size={14} className="mt-0.5 shrink-0 animate-spin text-accent" />}
                <span className="min-w-0 break-words">
                  {qr.status === 'expired' ? (zh ? '二维码已过期' : 'QR code expired')
                    : qr.status === 'error' ? qr.message
                      : qr.status === 'scanned' ? (zh ? '已扫码，请在手机上确认' : 'Scanned. Confirm on your phone.')
                        : (zh ? '请用手机扫码并确认' : 'Scan the QR code with your phone and confirm')}
                </span>
              </div>
              {qrActive && (
                <div className="flex flex-wrap items-center justify-center gap-2 text-[11.5px] text-[var(--text-muted)]">
                  <span role="timer" className="tabular-nums">
                    {zh ? `剩余 ${qrRemaining} 秒` : `${qrRemaining}s remaining`}
                  </span>
                  {qrCode.qrUrl && (
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() => {
                        const generation = qrGenRef.current
                        void navigator.clipboard.writeText(qrCode.qrUrl).then(() => {
                          if (generation === qrGenRef.current) setQrLinkCopied(true)
                        }).catch((err: unknown) => {
                          if (generation === qrGenRef.current) setFormError(imErrorMessage(err, zh))
                        })
                      }}
                    >
                      {qrLinkCopied ? (zh ? '已复制链接' : 'Link copied') : (zh ? '复制链接' : 'Copy link')}
                    </Button>
                  )}
                </div>
              )}
            </div>
          )}

          <div className="space-y-2 border-t border-[var(--theme-surface-border)]/70 pt-2.5">
            <div className="flex flex-wrap items-center gap-2">
              <Button size="sm" variant="ghost" disabled={testing} onClick={() => void handleTest()}>
                {testing ? <Loader2 size={12.5} className="animate-spin" /> : <Wifi size={12.5} />}
                <span>{zh ? '测试连接' : 'Test Connection'}</span>
              </Button>
              {connectionInUse && (
                <p className="m-0 text-[11.5px] text-[var(--text-muted)]">
                  {zh ? '同一凭据仅支持一个客户端连接，测试可能影响当前连接。'
                    : 'These credentials support one client connection. Testing may interrupt the current connection.'}
                </p>
              )}
            </div>
            {testResult && (
              <div
                role="status"
                className={`flex items-start gap-2 rounded-lg px-2.5 py-2 text-[11.5px] ${testResult.ok ? 'kv-im-success-banner' : 'border border-current bg-danger-soft text-danger'}`}
              >
                {testResult.ok ? <CheckCircle2 size={14} className="mt-0.5 shrink-0" /> : <XCircle size={14} className="mt-0.5 shrink-0" />}
                <span className="min-w-0 whitespace-pre-wrap break-words">{testResult.message}</span>
              </div>
            )}
          </div>
        </div>

        <div className="kv-im-section-card space-y-3.5">
          <div className="flex flex-wrap gap-3">
            <div className="min-w-0 flex-[3_1_16rem] space-y-1">
              <div className="text-[12px] font-medium text-[var(--text)]">
                {zh ? '会话路由模式' : 'Session Routing'}
              </div>
              <Select
                ariaLabel={zh ? '会话路由模式' : 'Session Routing'}
                value={sessionRouting}
                onChange={(value) => {
                  if (value === 'smart' || value === 'home_chat' || value === 'per_external_thread') setSessionRouting(value)
                }}
                options={[
                  { value: 'smart', label: zh ? '智能路由（私聊主对话 / 群聊子话题）' : 'Smart (DM Home / Group Topic)' },
                  { value: 'home_chat', label: zh ? '全部汇入 Bot 主对话' : 'Always Bot Home Chat' },
                  {
                    value: 'per_external_thread',
                    label: zh ? '全部按外部聊天独立子话题' : 'Always Topic per Thread',
                  },
                ]}
              />
            </div>
            {meta.supportsGroups && (
              <div className="min-w-0 flex-[2_1_12rem] space-y-1">
                <div className="text-[12px] font-medium text-[var(--text)]">
                  {zh ? '群聊响应策略' : 'Group Chat Policy'}
                </div>
                <Select
                  ariaLabel={zh ? '群聊响应策略' : 'Group Chat Policy'}
                  value={groupPolicy}
                  onChange={(value) => {
                    if (value === 'mention_only' || value === 'all_messages' || value === 'disabled') setGroupPolicy(value)
                  }}
                  options={[
                    { value: 'mention_only', label: zh ? '仅 @ 机器人时响应' : 'Mention Only (@)' },
                    { value: 'all_messages', label: zh ? '响应群内全部消息' : 'All Group Messages' },
                    { value: 'disabled', label: zh ? '忽略群聊（仅私聊）' : 'DM Only' },
                  ]}
                />
              </div>
            )}
          </div>

          <div className="space-y-2 border-t border-[var(--theme-surface-border)]/70 pt-3">
            <label htmlFor={fieldId + '-sender'} className="text-[12px] font-medium text-[var(--text)]">
              {zh
                ? '白名单发送者 ID（留空时可通过 6 位配对码审批加入）'
                : 'Allowed Senders (or approve strangers via 6-digit pairing)'}
            </label>
            <div className="flex items-center gap-2">
              <div className="flex-1">
                <Input
                  id={fieldId + '-sender'}
                  value={senderInput}
                  onChange={setSenderInput}
                  mono
                  autoComplete="off"
                  spellCheck={false}
                  onKeyDown={(event) => {
                    if (event.key !== 'Enter' || event.metaKey || event.ctrlKey || event.nativeEvent.isComposing) return
                    event.preventDefault()
                    addSenderTokens(senderInput)
                  }}
                  placeholder={zh ? '输入发送者 ID（点击添加，填 * 允许全部）' : 'Enter sender ID (* for all)'}
                />
              </div>
              <Button
                size="sm"
                variant="default"
                disabled={!senderInput.trim()}
                onClick={() => addSenderTokens(senderInput)}
              >
                <Plus size={12.5} />
                <span>{zh ? '添加' : 'Add'}</span>
              </Button>
            </div>
            {allowedSenders.length > 0 && (
              <div className="flex flex-wrap gap-1.5 pt-0.5">
                {allowedSenders.map((sender) => (
                  <span key={sender} className="kv-im-sender-chip">
                    <span>{sender}</span>
                    <button
                      type="button"
                      className="kv-im-sender-chip-remove"
                      aria-label={zh ? `移除 ${sender}` : `Remove ${sender}`}
                      onClick={() => {
                        if (autoWechatOwnerRef.current === sender) autoWechatOwnerRef.current = undefined
                        setAllowedSenders((current) => current.filter((id) => id !== sender))
                      }}
                    >
                      <X size={11} />
                    </button>
                  </span>
                ))}
              </div>
            )}
          </div>
        </div>

        <div className="kv-im-section-card divide-y divide-[var(--theme-surface-border)]/70">
          <div className="flex items-center justify-between gap-3 pb-2.5">
            <div>
              <div className="font-medium text-[var(--text)]">
                {zh ? '陌生人 6 位配对码审批保护' : '6-Digit Pairing Code Guard'}
              </div>
              <p className="m-0 mt-0.5 text-[11px] text-[var(--text-muted)]">
                {zh
                  ? '未在白名单的发送者首次发消息时，自动返回配对码并在设置页等待你一键批准。'
                  : 'Unknown senders receive a 6-digit pairing code awaiting desktop approval.'}
              </p>
            </div>
            <Toggle
              ariaLabel={zh ? '陌生人配对码保护' : 'Pairing guard'}
              checked={requirePairing}
              onChange={setRequirePairing}
            />
          </div>

          {meta.supportsProactivePush && (
            <div className="space-y-2 py-2.5">
              <div className="flex items-center justify-between gap-3">
                <div>
                  <div className="font-medium text-[var(--text)]">
                    {zh ? '主动推送定时任务与待拍板事项' : 'Proactive Push (Schedules & NeedsYou)'}
                  </div>
                  <p className="m-0 mt-0.5 text-[11px] text-[var(--text-muted)]">
                    {zh
                      ? '当 Bot 的定时任务完成或有事项需要你拍板时，主动推送到此 IM。'
                      : 'Pushes completed schedules and NeedsYou items to this IM channel.'}
                  </p>
                </div>
                <Toggle
                  ariaLabel={zh ? '主动推送' : 'Proactive push'}
                  checked={proactivePush}
                  onChange={setProactivePush}
                />
              </div>
              {proactivePush && (
                <CredentialInput
                  id={fieldId + '-push-chat-id'}
                  label={zh ? '主动推送目标会话 ID' : 'Proactive Push Target Chat ID'}
                  value={proactiveChatId}
                  onChange={setProactiveChatId}
                  placeholder={zh ? '留空时自动使用私聊会话' : 'Leave blank to use a direct chat'}
                />
              )}
            </div>
          )}
        </div>

        <section aria-labelledby={fieldId + '-conversation-settings'} className="kv-im-section-card space-y-3">
          <h3 id={fieldId + '-conversation-settings'} className="m-0 text-[12px] font-semibold text-[var(--text)]">
            {zh ? '对话与呈现体验' : 'Conversation & Presentation'}
          </h3>
          <SettingRow
            title={zh ? 'IM 聊天口吻优化' : 'Conversational IM Style'}
            hint={zh
              ? '按手机聊天习惯精简回复、先给结论，避免长篇论文式输出（不影响桌面端对话）。'
              : 'Concise, chat-native replies for mobile screens without affecting desktop chats.'}
          >
            <Toggle
              ariaLabel={zh ? 'IM 聊天口吻优化' : 'Conversational IM Style'}
              checked={interaction.conversationalStyle}
              onChange={(value) => updateInteraction({ conversationalStyle: value })}
            />
          </SettingRow>
          <SettingRow
            title={sttLabel}
            hint={zh ? '将收到的语音消息转录为文字后交给 Bot。' : 'Transcribes voice messages before passing them to the Bot.'}
          >
            <Toggle
              ariaLabel={sttLabel}
              checked={interaction.sttEnabled}
              onChange={(value) => updateInteraction({ sttEnabled: value })}
            />
          </SettingRow>
          {interaction.sttEnabled && (
            <div className="kv-im-option-inset space-y-1">
              <label htmlFor={fieldId + '-stt-model'} className="text-[12px] font-medium">
                {zh ? 'STT 模型（选填）' : 'STT model (optional)'}
              </label>
              <Input
                id={fieldId + '-stt-model'}
                value={interaction.sttModel}
                onChange={(value) => updateInteraction({ sttModel: value })}
                placeholder="whisper-1"
                spellCheck={false}
                mono
              />
            </div>
          )}
          {meta.supportsStreaming && (
            <SettingRow
              title={zh ? '实时流式回复' : 'Streaming Replies'}
              hint={platform === 'qq'
                ? qqMarkdown
                  ? (zh ? '在 QQ 私聊中边生成边更新 Markdown 回复。' : 'Streams Markdown replies in QQ direct chats.')
                  : (zh ? 'QQ 私聊流式依赖原生 Markdown，开启原生 Markdown 后生效。' : 'QQ C2C streaming requires Native Markdown to be enabled.')
                : (zh ? '边生成边刷新消息卡片或流式草稿气泡。' : 'Updates message cards or draft bubbles as the reply is generated.')}
            >
              <Toggle
                ariaLabel={zh ? '实时流式回复' : 'Streaming replies'}
                checked={streamReply}
                onChange={setStreamReply}
              />
            </SettingRow>
          )}
          {platform === 'qq' && (
            <SettingRow
              title={zh ? '原生 Markdown 渲染' : 'Native Markdown'}
              hint={zh
                ? 'QQ 不允许发送 Markdown 时，自动改发纯文本。'
                : 'Falls back to plain text if QQ disallows Markdown.'}
            >
              <Toggle
                ariaLabel={zh ? '原生 Markdown 渲染' : 'Native Markdown'}
                checked={qqMarkdown}
                onChange={setQqMarkdown}
              />
            </SettingRow>
          )}
          <SettingRow
            title={zh ? '拟人分段气泡' : 'Human-like Multi-Bubble Replies'}
            hint={(
              <>
                {zh
                  ? '将回复拆成短气泡，按打字节奏逐条发送。'
                  : 'Splits replies into short bubbles and sends them at a natural pace.'}
                {segmentationHint && <span className="mt-0.5 block">{segmentationHint}</span>}
              </>
            )}
          >
            <Toggle
              ariaLabel={zh ? '拟人分段气泡' : 'Human-like Multi-Bubble Replies'}
              checked={segmentedReply}
              onChange={(value) => updateInteraction({ segmentedReply: value })}
            />
          </SettingRow>
          {segmentedReply && (
            <div className="kv-im-option-inset space-y-2.5">
              <SettingRow
                title={zh ? '实时边生成边分段' : 'Send Bubbles as Generated'}
                hint={zh ? '每段生成后即可发送，适用于非流式文本回复。' : 'Sends each completed bubble during generation for non-streaming text replies.'}
              >
                <Toggle
                  ariaLabel={zh ? '实时边生成边分段' : 'Send Bubbles as Generated'}
                  checked={interaction.realtimeSegmenting}
                  onChange={(value) => updateInteraction({ realtimeSegmenting: value })}
                />
              </SettingRow>
              <SettingRow
                title={zh ? '去掉气泡末尾句号' : 'Remove Trailing Periods'}
                hint={zh ? '省略每条气泡末尾的句号。' : 'Omits the period at the end of each bubble.'}
              >
                <Toggle
                  ariaLabel={zh ? '去掉气泡末尾句号' : 'Remove Trailing Periods'}
                  checked={stripTrailingPeriod}
                  onChange={(value) => updateInteraction({ stripTrailingPeriod: value })}
                />
              </SettingRow>
            </div>
          )}
          <SettingRow
            title={zh ? '连发消息防抖合并' : 'Rapid-Message Coalescing'}
            hint={zh
              ? '把短时间内连续发送的多条短消息合并为一轮交给 Bot（/stop、/approve 立即生效）。'
              : 'Merges rapid back-to-back messages into one turn (commands execute immediately).'}
          >
            <Select
              className={zh ? 'w-36' : 'w-44'}
              ariaLabel={zh ? '连发消息防抖合并' : 'Rapid-Message Coalescing'}
              value={String(interaction.debounceMs)}
              onChange={(value) => updateInteraction({ debounceMs: Number(value) })}
              options={[
                { value: '0', label: zh ? '关闭' : 'Off' },
                { value: '1500', label: zh ? '1.5 秒（推荐）' : '1.5s (Recommended)' },
                { value: '3000', label: zh ? '3 秒' : '3s' },
              ]}
            />
          </SettingRow>
          <div className="space-y-3 border-t border-[var(--theme-surface-border)] pt-3">
            <SettingRow
              title={zh ? '已读表情与输入中提示' : 'Acknowledgment & Typing Indicators'}
              hint={zh ? '收到消息后，在平台支持时显示表情回应或输入状态。' : 'Shows a reaction or typing indicator on supported platforms.'}
            >
              <Toggle
                ariaLabel={zh ? '已读表情与输入中提示' : 'Acknowledgment & Typing Indicators'}
                checked={interaction.preAckEmoji}
                onChange={(value) => updateInteraction({ preAckEmoji: value })}
              />
            </SettingRow>
            <SettingRow
              title={zh ? '耗时工具进度提示' : 'Long-Running Tool Status'}
              hint={zh ? '工具执行较久时，在聊天中提示进度。' : 'Shows a progress hint when a tool takes a while.'}
            >
              <Toggle
                ariaLabel={zh ? '耗时工具进度提示' : 'Long-Running Tool Status'}
                checked={interaction.showToolStatus}
                onChange={(value) => updateInteraction({ showToolStatus: value })}
              />
            </SettingRow>
          </div>
          <div className="space-y-3 border-t border-[var(--theme-surface-border)] pt-3">
            <SettingRow
              title={zh ? '本地文转图（T2I）' : 'Local Text-to-Image (T2I)'}
              hint={zh ? '在本机将文本渲染成图片，保留 Markdown 排版。' : 'Renders text locally as an image to preserve Markdown formatting.'}
            >
              <Select
                className={zh ? 'w-40' : 'w-44'}
                menuMinWidth={zh ? undefined : 200}
                ariaLabel={zh ? '本地文转图（T2I）' : 'Local Text-to-Image (T2I)'}
                value={interaction.t2iMode}
                onChange={(value) => {
                  if (value === 'auto' || value === 'always' || value === 'off') updateInteraction({ t2iMode: value })
                }}
                options={[
                  { value: 'auto', label: zh ? '自动（弱渲染/长文）' : 'Auto (Plain / Long Text)' },
                  { value: 'always', label: zh ? '始终转图' : 'Always Render' },
                  { value: 'off', label: zh ? '关闭' : 'Off' },
                ]}
              />
            </SettingRow>
            {interaction.t2iMode === 'auto' && (
              <NumberSetting
                label={zh ? '文转图字数阈值' : 'Text-to-Image Threshold'}
                hint={zh ? '80–4000 字，默认 320 字。' : '80–4000 characters. Defaults to 320.'}
                range={T2I_THRESHOLD}
                value={interaction.t2iWordThreshold}
                onChange={(value) => updateInteraction({ t2iWordThreshold: value })}
              />
            )}
          </div>
        </section>

        <details className="kv-im-section-card kv-im-advanced" key={editingId}>
          <summary>
            {zh ? '群聊上下文与安全防护' : 'Group Context & Safety'}
            <ChevronDown size={14} aria-hidden="true" />
          </summary>
          <div className="kv-im-advanced-body space-y-3 border-t border-[var(--theme-surface-border)]">
            {meta.supportsGroups && (
              <>
                <NumberSetting
                  label={zh ? '群聊背景记忆条数' : 'Group Context Window'}
                  hint={zh ? '最多 50 条。填 0 关闭。' : 'Up to 50 recent messages. Enter 0 to turn off.'}
                  range={GROUP_CONTEXT_WINDOW}
                  value={interaction.groupContextWindow}
                  onChange={(value) => updateInteraction({ groupContextWindow: value })}
                />
                <SettingRow
                  title={zh ? '忽略 @全体成员' : 'Ignore @Everyone'}
                  hint={zh ? '群聊中的「@全体成员」不会触发 Bot。' : 'Prevents group-wide mentions from triggering the Bot.'}
                >
                  <Toggle
                    ariaLabel={zh ? '忽略 @全体成员' : 'Ignore @Everyone'}
                    checked={interaction.ignoreAtAll}
                    onChange={(value) => updateInteraction({ ignoreAtAll: value })}
                  />
                </SettingRow>
              </>
            )}
            <SettingRow
              title={<label htmlFor={fieldId + '-wake-prefix'}>{zh ? '唤醒前缀' : 'Wake Prefix'}</label>}
              hint={meta.supportsGroups
                ? (zh ? '可选，群聊中可用此前缀代替 @ 机器人。' : 'Optional. Use this prefix in group chats to wake the Bot.')
                : (zh ? '可选，Bot 会移除消息开头匹配的前缀。' : 'Optional. A matching prefix is removed from the start of the message.')}
            >
              <div className="w-28">
                <Input
                  id={fieldId + '-wake-prefix'}
                  placeholder={zh ? '如 ! 或小K' : 'e.g. ! or Kivio'}
                  value={interaction.wakePrefix}
                  onChange={(value) => updateInteraction({ wakePrefix: value })}
                  autoComplete="off"
                  spellCheck={false}
                />
              </div>
            </SettingRow>
            <NumberSetting
              label={zh ? '每分钟频率限流' : 'Rate Limit per Minute'}
              hint={zh ? '每个会话每分钟最多 300 条。填 0 不限。' : 'Up to 300 messages per chat per minute. Enter 0 for unlimited.'}
              range={RATE_LIMIT}
              value={interaction.rateLimitPerMin}
              onChange={(value) => updateInteraction({ rateLimitPerMin: value })}
            />
            <div className="space-y-1">
              <label htmlFor={fieldId + '-blocked-senders'} className="font-medium text-[var(--text)]">
                {zh ? '屏蔽发件人黑名单' : 'Blocked Senders'}
              </label>
              <TextArea
                id={fieldId + '-blocked-senders'}
                aria-describedby={fieldId + '-blocked-senders-hint'}
                value={interaction.blockedSenders}
                onChange={(value) => updateInteraction({ blockedSenders: value })}
                mono
                spellCheck={false}
              />
              <p id={fieldId + '-blocked-senders-hint'} className="m-0 text-[11px] text-[var(--text-muted)]">
                {zh ? '发件人 ID 用逗号或换行分隔。' : 'Separate sender IDs with commas or newlines.'}
              </p>
            </div>
          </div>
        </details>
      </div>

      {(qr.status === 'confirmed' || formError) && (
        <div className="kv-im-modal-notices">
          {qr.status === 'confirmed' && (
            <div role="status" className="kv-im-success-banner flex shrink-0 items-start gap-2 rounded-xl px-3 py-2.5 text-[12px]">
              <CheckCircle2 size={16} className="mt-0.5 shrink-0" />
              <div>
                <p className="m-0 font-semibold">{zh ? '扫码已确认' : 'QR scan confirmed'}</p>
                <p className="m-0 mt-0.5">
                  {zh ? `点击「${saveLabel}」完成接入。` : `Click “${saveLabel}” to finish connecting.`}
                </p>
              </div>
            </div>
          )}
          {formError && (
            <div role="alert" className="kv-im-error-bar custom-scrollbar max-h-32 shrink-0 overflow-y-auto">
              <XCircle size={15} className="mt-0.5 shrink-0" />
              <span className="min-w-0 flex-1 whitespace-pre-wrap break-words">{formError}</span>
            </div>
          )}
        </div>
      )}

      {/* Footer */}
      <div className="kv-im-modal-footer">
        <div className="flex items-center gap-2">
          <Toggle
            ariaLabel={zh ? '保存后立即连接' : 'Enable immediately'}
            checked={enabled}
            onChange={setEnabled}
          />
          <span className="text-[12px] text-[var(--text-muted)]">
            {zh ? '启用并自动连接' : 'Enable & connect'}
          </span>
        </div>
        <div className="flex items-center gap-2">
          <Button size="sm" variant="ghost" onClick={handleClose}>
            {zh ? '取消' : 'Cancel'}
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={saving || !botId}
            onClick={() => void handleSave()}
          >
            {saving ? <RefreshCw size={12.5} className="animate-spin" /> : null}
            <span>{saveLabel}</span>
          </Button>
        </div>
      </div>
    </dialog>
  )
}
