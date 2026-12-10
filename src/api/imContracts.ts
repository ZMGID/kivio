export type ImPlatform =
  | 'feishu' | 'wecom' | 'wechat' | 'qq' | 'telegram' | 'dingtalk' | 'discord'
  | 'slack' | 'onebot' | 'kook' | 'mattermost' | 'matrix' | 'imessage'

export type ImSessionRouting = 'smart' | 'home_chat' | 'per_external_thread'

export type ImGroupPolicy = 'mention_only' | 'all_messages' | 'disabled'

export type ImT2iMode = 'auto' | 'always' | 'off'

export type ImChannelStatus =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'paused'
  | 'error'

export interface ImPlatformOptions {
  serverUrl?: string
  imessageDbPath?: string
  imessageService?: string
  feishuDomain?: 'feishu' | 'lark' | string | null
  qqSandbox?: boolean
  qqMarkdown?: boolean | null
  wechatBaseUrl?: string | null
  wechatBotId?: string | null
  wechatOwnerUserId?: string | null
  conversationalStyle?: boolean | null
  segmentedReply?: boolean | null
  debounceMs?: number | null
  preAckEmoji?: boolean
  showToolStatus?: boolean
  realtimeSegmenting?: boolean
  stripTrailingPeriod?: boolean
  t2iMode?: ImT2iMode
  t2iWordThreshold?: number
  groupContextWindow?: number
  wakePrefix?: string
  ignoreAtAll?: boolean
  rateLimitPerMin?: number
  blockedSenders?: string[]
  sttEnabled?: boolean
  sttModel?: string
}

export interface ImChannelSecrets {
  botToken?: string
  appToken?: string
  appId?: string
  appSecret?: string
  botId?: string
  secret?: string
  wechatBotToken?: string
  wechatIlinkBotId?: string
}

export interface ImChannelConfig {
  id: string
  platform: ImPlatform
  botId: string
  displayName: string
  enabled: boolean
  credentialRef: string
  identityFingerprint?: string | null
  sessionRouting: ImSessionRouting
  groupPolicy: ImGroupPolicy
  allowedSenders: string[]
  requirePairing: boolean
  streamReply: boolean
  proactivePush: boolean
  proactiveChatId?: string | null
  platformOptions: ImPlatformOptions
  createdAt: number
  updatedAt: number
}

export interface ImChannelHealth {
  channelId: string
  status: ImChannelStatus
  lastError?: string | null
  connectedAt?: number | null
  lastMessageAt?: number | null
  reconnectAttempt: number
  botUsername?: string | null
}

export interface ImChannelSummary extends ImChannelConfig {
  health: ImChannelHealth
  hasCredentials: boolean
  botName?: string | null
  botPaused: boolean
}

export interface ImPairingRequest {
  code: string
  channelId: string
  platform: ImPlatform
  senderId: string
  senderName?: string | null
  chatId: string
  sampleText: string
  createdAt: number
  expiresAt: number
  isGroup?: boolean
}

export interface ImSnapshot {
  channels: ImChannelSummary[]
  pairings: ImPairingRequest[]
}

export interface ImChannelCreateInput {
  platform: ImPlatform
  botId: string
  displayName: string
  enabled?: boolean
  secrets: ImChannelSecrets
  sessionRouting?: ImSessionRouting
  groupPolicy?: ImGroupPolicy
  allowedSenders?: string[]
  requirePairing?: boolean
  streamReply?: boolean
  proactivePush?: boolean
  proactiveChatId?: string | null
  platformOptions?: ImPlatformOptions
}

export interface ImChannelUpdateInput {
  botId?: string
  displayName?: string
  enabled?: boolean
  secrets?: ImChannelSecrets
  sessionRouting?: ImSessionRouting
  groupPolicy?: ImGroupPolicy
  allowedSenders?: string[]
  requirePairing?: boolean
  streamReply?: boolean
  proactivePush?: boolean
  proactiveChatId?: string | null
  platformOptions?: ImPlatformOptions
}

export interface ImTestResult {
  ok: boolean
  message: string
  botUsername?: string | null
}

export interface ImQrStartResult {
  sessionId: string
  qrUrl: string
  qrSvg: string
  expiresInSecs: number
}

export interface ImQrPollResult {
  status: 'pending' | 'scanned' | 'confirmed' | 'expired' | 'error' | string
  message?: string | null
  secrets?: ImChannelSecrets | null
  platformOptions?: ImPlatformOptions | null
  suggestedName?: string | null
}

export interface ImPlatformMeta {
  id: ImPlatform
  zhName: string
  enName: string
  shortTag: string
  enShortTag?: string
  supportsProactivePush: boolean
  supportsGroups: boolean
  supportsStreaming: boolean
  supportsQrOnboarding: boolean
  requiresSecrets?: boolean
  macOnly?: boolean
  zhSummary: string
  enSummary: string
  zhGuide: string
  enGuide: string
}

export const IM_PLATFORMS: ImPlatformMeta[] = [
  {
    id: 'feishu',
    requiresSecrets: true,
    zhName: '飞书 / Lark',
    enName: 'Feishu / Lark',
    shortTag: '飞书',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: true,
    supportsQrOnboarding: true,
    zhSummary: '官方 Protobuf 长连接 · 支持流式卡片、按钮审批与一键扫码建应用',
    enSummary: 'Official WebSocket · Streaming cards, approval buttons & QR app bootstrap',
    zhGuide: '可直接点击「一键扫码创建应用」自动获取凭证；也可在飞书开放平台创建企业自建应用、开启机器人能力并在「事件与回调」中选择「使用长连接接收事件」后填入 App ID 与 App Secret。',
    enGuide: 'Use One-Click QR Setup to provision automatically, or create a custom app in Feishu/Lark Open Platform, enable Bot & Long Connection events, and enter App ID + App Secret.',
  },
  {
    id: 'wecom',
    requiresSecrets: true,
    zhName: '企业微信',
    enName: 'WeCom',
    shortTag: '企微',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: true,
    supportsQrOnboarding: false,
    zhSummary: '智能机器人长连接 WSS · 免公网 IP、原生流式回复与主动推送',
    enSummary: 'AI Bot WebSocket · No public IP, native streaming & proactive push',
    zhGuide: '在企业微信客户端「工作台 → 智能机器人」或管理后台创建机器人，连接方式选择「使用长连接」，复制 Bot ID 与 Secret（Secret 创建时仅展示一次）。',
    enGuide: 'Create an AI Bot in WeCom Workspace or Admin Console, choose Long Connection (WebSocket), and copy Bot ID & Secret.',
  },
  {
    id: 'wechat',
    requiresSecrets: true,
    zhName: '微信（个人）',
    enName: 'WeChat (Personal)',
    shortTag: '微信',
    supportsProactivePush: true,
    supportsGroups: false,
    supportsStreaming: false,
    supportsQrOnboarding: true,
    zhSummary: '腾讯官方 iLink Bot 协议 · 手机扫码直连、免公网 IP、支持图文附件',
    enSummary: 'Official Tencent iLink Bot API · QR login, long polling & CDN media',
    zhGuide: '点击「生成微信登录二维码」，用手机微信扫码并确认即可接入。注意：同一微信号同一时刻仅支持一个客户端轮询，避免与其他网关同时运行。',
    enGuide: 'Click Generate QR Code and scan with mobile WeChat. Note: only one client may poll a given WeChat iLink token at a time.',
  },
  {
    id: 'qq',
    requiresSecrets: true,
    zhName: 'QQ 机器人',
    enName: 'QQ Bot',
    shortTag: 'QQ',
    supportsProactivePush: false,
    supportsGroups: true,
    supportsStreaming: true,
    supportsQrOnboarding: true,
    zhSummary: '官方 Bot API v2 · 扫码绑定、原生 Markdown、私聊流式与群聊 @',
    enSummary: 'Official QQ Bot API v2 · QR bind, native Markdown, C2C streaming & Group @',
    zhGuide: '可直接点击「一键扫码绑定 QQ 机器人」，用手机 QQ 扫码自动创建/关联并回填 App ID 与 App Secret；也可手动填入在 QQ 开放平台申请的凭证。',
    enGuide: 'Use One-Click QR Binding with mobile QQ to auto-fill App ID + App Secret, or enter credentials manually from QQ Open Platform.',
  },
  {
    id: 'telegram',
    requiresSecrets: true,
    zhName: 'Telegram',
    enName: 'Telegram',
    shortTag: 'TG',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: true,
    supportsQrOnboarding: false,
    zhSummary: 'Bot API 长轮询 · 支持原生流式草稿、内联审批按钮与代理穿透',
    enSummary: 'Bot API Long Polling · Native draft streaming, inline approvals & proxy',
    zhGuide: '在 Telegram 中向 @BotFather 发送 /newbot 创建机器人并复制 Bot Token。连接自动复用 Kivio「设置 → 网络代理」。',
    enGuide: 'Message @BotFather with /newbot to obtain a Bot Token. Automatically uses Kivio Network Proxy settings.',
  },
  {
    id: 'dingtalk',
    requiresSecrets: true,
    zhName: '钉钉机器人',
    enName: 'DingTalk',
    shortTag: '钉钉',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    zhSummary: 'Stream 长连接',
    enSummary: 'Stream WSS',
    zhGuide: '在钉钉开放平台「应用开发 → 企业内部应用 → 机器人」开启「Stream 模式」并发布应用，复制 Client ID 与 Client Secret（免公网 IP）。',
    enGuide: 'In DingTalk Open Platform, go to App Development → Internal Apps → Bot, enable Stream mode, and publish the app. Copy the Client ID and Client Secret. No public IP is required.',
  },
  {
    id: 'discord',
    requiresSecrets: true,
    zhName: 'Discord',
    enName: 'Discord',
    shortTag: 'Discord',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    zhSummary: 'Gateway WSS',
    enSummary: 'Gateway WSS',
    zhGuide: '在 Discord Developer Portal 创建应用并开启「Message Content Intent」，复制 Bot Token 并邀请机器人进服务器或私聊使用。',
    enGuide: 'Create an app in the Discord Developer Portal and enable Message Content Intent. Copy the Bot Token, then invite the bot to a server or use it in direct messages.',
  },
  {
    id: 'slack',
    zhName: 'Slack',
    enName: 'Slack',
    shortTag: 'Slack',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: true,
    supportsQrOnboarding: false,
    requiresSecrets: true,
    zhSummary: 'Socket Mode WSS',
    enSummary: 'Socket Mode WSS',
    zhGuide: '在 Slack API 应用设置中开启「Socket Mode」，生成具有 connections:write 权限的 xapp- Token，再安装应用获取 xoxb- Bot Token（免公网 IP）。',
    enGuide: 'Enable Socket Mode in your Slack app settings. Generate an xapp- token with connections:write and install the app to get an xoxb- bot token. No public IP is required.',
  },
  {
    id: 'onebot',
    zhName: 'QQ 个人号 (OneBot)',
    enName: 'QQ (OneBot v11)',
    shortTag: 'OneBot',
    enShortTag: 'OneBot',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    requiresSecrets: false,
    zhSummary: 'OneBot v11 WS',
    enSummary: 'OneBot v11 WS',
    zhGuide: '连接本机或局域网运行的 NapCat / Lagrange / LLOneBot 正向 WebSocket 服务。留空 Token 表示无鉴权直连。',
    enGuide: 'Connect to a forward WebSocket server from NapCat, Lagrange, or LLOneBot on your computer or local network. Leave the access token blank if the server uses no authentication.',
  },
  {
    id: 'kook',
    zhName: 'KOOK (开黑啦)',
    enName: 'KOOK',
    shortTag: 'KOOK',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    requiresSecrets: true,
    zhSummary: 'Gateway WSS',
    enSummary: 'Gateway WSS',
    zhGuide: '在 KOOK 开发者中心创建机器人，连接模式选择「WebSocket」，复制 Bot Token。',
    enGuide: 'Create a bot in the KOOK Developer Center, choose WebSocket as the connection mode, and copy the bot token.',
  },
  {
    id: 'mattermost',
    zhName: 'Mattermost',
    enName: 'Mattermost',
    shortTag: 'Mattermost',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    requiresSecrets: true,
    zhSummary: 'WebSocket v4',
    enSummary: 'WebSocket v4',
    zhGuide: '在 Mattermost 系统控制台启用 Bot 账号并创建 Bot Access Token，然后填入服务器地址和 Token。',
    enGuide: 'Enable bot accounts in the Mattermost System Console. Create a bot access token and enter it along with the server URL.',
  },
  {
    id: 'matrix',
    zhName: 'Matrix',
    enName: 'Matrix',
    shortTag: 'Matrix',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    requiresSecrets: true,
    zhSummary: 'Client-Server v3',
    enSummary: 'Client-Server v3',
    zhGuide: '填入 Matrix Homeserver 地址（如 https://matrix.org 或自建 Synapse / Conduit）和 Bot 账号的 Access Token。',
    enGuide: 'Enter your Matrix homeserver URL (such as https://matrix.org or a self-hosted Synapse or Conduit server) and the bot account’s access token.',
  },
  {
    id: 'imessage',
    zhName: 'iMessage (macOS)',
    enName: 'iMessage (macOS)',
    shortTag: 'iMessage',
    supportsProactivePush: true,
    supportsGroups: true,
    supportsStreaming: false,
    supportsQrOnboarding: false,
    requiresSecrets: false,
    macOnly: true,
    zhSummary: '本机 Messages',
    enSummary: 'macOS Messages',
    zhGuide: '仅支持 macOS。请在「系统设置 → 隐私与安全性 → 完全磁盘访问权限」中授权 Kivio，并在「自动化」中允许 Kivio 控制「信息」App。',
    enGuide: 'Available on macOS only. In System Settings → Privacy & Security, grant Kivio Full Disk Access and allow it to control Messages under Automation.',
  },
]

export function getImPlatformMeta(platform: ImPlatform): ImPlatformMeta {
  return IM_PLATFORMS.find((p) => p.id === platform) ?? IM_PLATFORMS[0]
}

export function isImStreamingEnabled(meta: ImPlatformMeta, streamReply: boolean, qqMarkdown?: ImPlatformOptions['qqMarkdown']): boolean {
  return streamReply && meta.supportsStreaming && (meta.id !== 'qq' || qqMarkdown !== false)
}

export function isImSegmentationEnabled(platform: ImPlatform, segmentedReply?: ImPlatformOptions['segmentedReply']): boolean {
  return segmentedReply ?? (platform === 'wechat')
}
