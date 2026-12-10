import { beforeAll, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { api } from '../../api/tauri'
import { ImChannelsTab } from './ImChannelsTab'
import { BotImSection } from './BotImSection'
import { ImChannelModal } from './ImChannelModal'
import type { ImChannelSecrets, ImPlatform, ImPlatformOptions, ImQrPollResult, ImSnapshot } from '../../api/imContracts'
import type { BotSummary } from '../../api/botContracts'

const mockApprovePairing = vi.fn()
const mockCreateChannel = vi.fn()
const mockUpdateChannel = vi.fn()
const mockStartFeishuQr = vi.fn()
const mockPollFeishuQr = vi.fn()
const mockStartQqQr = vi.fn()
const mockPollQqQr = vi.fn()
let emitImChanged: ((snapshot: ImSnapshot) => void) | undefined
let emitBotsChanged: ((snapshot: { bots: BotSummary[] }) => void) | undefined

beforeAll(() => {
  HTMLDialogElement.prototype.showModal ??= function showModal(this: HTMLDialogElement) {
    this.setAttribute('open', '')
  }
  HTMLDialogElement.prototype.close ??= function close(this: HTMLDialogElement) {
    this.removeAttribute('open')
  }
})

const SAMPLE_BOTS: BotSummary[] = [
  {
    id: 'bot_main',
    slug: 'xiaok',
    name: '小K主力助理',
    avatar: { kind: 'mascot', id: 'seahorse' },
    color: 'var(--accent)',
    homeConversationId: 'conv_home',
    runtime: { followDefault: true, agentRuntime: { kind: 'builtin' } },
    inheritGlobalL1: true,
    knowledgeBaseIds: [],
    paused: false,
    firstRun: false,
    tidyUp: { enabled: true, every: 'night', consecutiveFailures: 0 },
    itemsStaleDays: 5,
    itemsSeenEventId: 0,
    sortOrder: 0,
    createdAt: 1,
    updatedAt: 1,
    homePath: '/tmp/bots/xiaok',
    skillsPath: '/tmp/bots/xiaok/skills',
    exclusiveSkills: [],
    soulSignature: 's1',
    memorySignature: 'm1',
    itemsLastEventId: 0,
    needsYouCount: 0,
    workingCount: 0,
    waitingCount: 0,
    unseenItemActivity: false,
  },
]

const SAMPLE_SNAPSHOT: ImSnapshot = {
  channels: [
    {
      id: 'im_1',
      platform: 'feishu',
      botId: 'bot_main',
      displayName: '飞书 · 小K',
      enabled: true,
      credentialRef: 'kivio.im.im_1',
      sessionRouting: 'smart',
      groupPolicy: 'mention_only',
      allowedSenders: ['ou_owner'],
      requirePairing: true,
      streamReply: true,
      proactivePush: true,
      platformOptions: { feishuDomain: 'feishu' },
      createdAt: 100,
      updatedAt: 100,
      health: {
        channelId: 'im_1',
        status: 'connected',
        reconnectAttempt: 0,
        botUsername: 'cli_test',
      },
      hasCredentials: true,
      botName: '小K主力助理',
      botPaused: false,
    },
    {
      id: 'im_2',
      platform: 'wechat',
      botId: 'bot_main',
      displayName: '个人微信 · 小K',
      enabled: true,
      credentialRef: 'kivio.im.im_2',
      sessionRouting: 'per_external_thread',
      groupPolicy: 'disabled',
      allowedSenders: ['wx_owner'],
      requirePairing: true,
      streamReply: true,
      proactivePush: true,
      platformOptions: {},
      createdAt: 101,
      updatedAt: 101,
      health: {
        channelId: 'im_2',
        status: 'disconnected',
        reconnectAttempt: 0,
      },
      hasCredentials: true,
      botName: '小K主力助理',
      botPaused: false,
    },
  ],
  pairings: [
    {
      code: 'K7P9M2',
      channelId: 'im_1',
      platform: 'feishu',
      senderId: 'ou_guest',
      senderName: '测试访客',
      chatId: 'oc_guest',
      sampleText: '你好，请帮我查一下排期',
      createdAt: 200,
      expiresAt: 9999999999,
    },
  ],
}

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => true,
  api: {
    imSnapshot: vi.fn(async () => SAMPLE_SNAPSHOT),
    imApprovePairing: (...args: unknown[]) => mockApprovePairing(...args),
    imRejectPairing: vi.fn(async () => ({ ...SAMPLE_SNAPSHOT, pairings: [] })),
    imCreateChannel: (...args: unknown[]) => mockCreateChannel(...args),
    imUpdateChannel: (...args: unknown[]) => mockUpdateChannel(...args),
    imTestChannel: vi.fn(),
    imReconnectChannel: vi.fn(async () => SAMPLE_SNAPSHOT),
    imDeleteChannel: vi.fn(async () => {}),
    imStartFeishuQr: () => mockStartFeishuQr(),
    imPollFeishuQr: (id: string) => mockPollFeishuQr(id),
    imStartQqQr: () => mockStartQqQr(),
    imPollQqQr: (id: string) => mockPollQqQr(id),
    onImChanged: vi.fn(async (listener: typeof emitImChanged) => {
      emitImChanged = listener
      return () => { emitImChanged = undefined }
    }),
    botsGetSnapshot: vi.fn(async () => ({ bots: SAMPLE_BOTS })),
    onBotsChanged: vi.fn(async (listener: typeof emitBotsChanged) => {
      emitBotsChanged = listener
      return () => { emitBotsChanged = undefined }
    }),
  },
}))

describe('Settings ImChannelsTab & BotImSection', () => {
  beforeEach(() => {
    emitImChanged?.(SAMPLE_SNAPSHOT)
    emitBotsChanged?.({ bots: SAMPLE_BOTS })
    mockApprovePairing.mockReset()
    mockApprovePairing.mockResolvedValue({ ...SAMPLE_SNAPSHOT, pairings: [] })
    mockCreateChannel.mockReset().mockResolvedValue(SAMPLE_SNAPSHOT.channels[0])
    mockUpdateChannel.mockReset()
    mockUpdateChannel.mockResolvedValue(SAMPLE_SNAPSHOT.channels[0])
    vi.mocked(api.imTestChannel).mockReset().mockResolvedValue({ ok: true, message: 'Connection successful' })
    mockStartFeishuQr.mockReset().mockResolvedValue({
      sessionId: 'feishu_session',
      qrSvg: '<svg aria-label="Test QR code" role="img"></svg>',
      qrUrl: 'https://example.test/setup',
      expiresInSecs: 90,
    })
    mockPollFeishuQr.mockReset()
    mockStartQqQr.mockReset().mockResolvedValue({
      sessionId: 'qq_session',
      qrSvg: '<svg aria-label="QQ QR code" role="img"></svg>',
      qrUrl: 'https://q.qq.com/qqbot/openclaw/connect.html?task_id=t1&_wv=2',
      expiresInSecs: 300,
    })
    mockPollQqQr.mockReset()
  })

  it('renders Settings IM tab with segmented filters and pairing approval', async () => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="zh" />)

    await waitFor(() => {
      expect(screen.getByText('飞书 · 小K')).toBeInTheDocument()
      expect(screen.getByText('个人微信 · 小K')).toBeInTheDocument()
      expect(screen.getByText('K7P9M2')).toBeInTheDocument()
    })

    await user.click(screen.getByRole('tab', { name: /在线/ }))
    expect(screen.getByText('飞书 · 小K')).toBeInTheDocument()
    expect(screen.queryByText('个人微信 · 小K')).not.toBeInTheDocument()

    await user.click(screen.getByRole('button', { name: /查看待配对/ }))
    await user.click(screen.getByRole('button', { name: /批准加入白名单/ }))
    await waitFor(() => {
      expect(mockApprovePairing).toHaveBeenCalledWith('K7P9M2')
      expect(screen.queryByText('K7P9M2')).not.toBeInTheDocument()
    })
  })

  it('renders all channels mounted to a Bot inside BotImSection (1 Bot <-> N Channels)', async () => {
    render(<BotImSection botId="bot_main" lang="zh" />)

    await waitFor(() => {
      expect(screen.getByText('飞书 · 小K')).toBeInTheDocument()
      expect(screen.getByText('个人微信 · 小K')).toBeInTheDocument()
      expect(screen.getByText('· 智能路由')).toBeInTheDocument()
      expect(screen.getByText('· 独立子话题')).toBeInTheDocument()
      expect(screen.getByText(/2 个/)).toBeInTheDocument()
      expect(screen.getByRole('button', { name: /1 待配对/ })).toBeInTheDocument()
    })
  })

  it('shows routing, segmentation, streaming, and text-to-image on the matching channel cards', async () => {
    const [feishu, wechat] = SAMPLE_SNAPSHOT.channels
    render(<ImChannelsTab lang="zh" />)
    const feishuCard = (await screen.findByRole('heading', { name: feishu.displayName })).closest('article')
    const wechatCard = screen.getByRole('heading', { name: wechat.displayName }).closest('article')

    expect(feishuCard).toContainElement(screen.getByText('智能路由'))
    expect(feishuCard).toContainElement(screen.getByText('流式回复'))
    expect(wechatCard).toContainElement(screen.getByText('独立子话题'))
    expect(wechatCard).toHaveTextContent('实时分段')
    expect(wechatCard).toHaveTextContent('文转图')
    expect(feishuCard).not.toHaveTextContent('文转图')

    const segmentedFeishu = {
      ...feishu,
      sessionRouting: 'home_chat',
      platformOptions: { ...feishu.platformOptions, segmentedReply: true },
    } satisfies ImSnapshot['channels'][number]
    const qq = {
      ...feishu,
      id: 'im_qq',
      platform: 'qq',
      displayName: 'QQ · 小K',
      platformOptions: { segmentedReply: true },
    } satisfies ImSnapshot['channels'][number]
    const unsegmentedWechat = { ...wechat, platformOptions: { segmentedReply: false, t2iMode: 'off' as const } }
    act(() => emitImChanged?.({
      ...SAMPLE_SNAPSHOT,
      channels: [segmentedFeishu, unsegmentedWechat, qq],
    }))

    const qqCard = screen.getByRole('heading', { name: qq.displayName }).closest('article')
    expect(feishuCard).toContainElement(screen.getByText('主对话'))
    expect(feishuCard).not.toHaveTextContent('实时分段')
    expect(wechatCard).not.toHaveTextContent('实时分段')
    expect(wechatCard).not.toHaveTextContent('文转图')
    expect(qqCard).toHaveTextContent('实时分段')
    expect(qqCard).toHaveTextContent('流式回复')
    expect(qqCard).not.toHaveTextContent('文转图')

    act(() => emitImChanged?.({
      ...SAMPLE_SNAPSHOT,
      channels: [
        { ...segmentedFeishu, streamReply: false, platformOptions: { ...segmentedFeishu.platformOptions, t2iMode: 'always' } },
        unsegmentedWechat,
        { ...qq, platformOptions: { ...qq.platformOptions, qqMarkdown: false, realtimeSegmenting: false } },
      ],
    }))

    expect(feishuCard).toHaveTextContent('拟人分段')
    expect(feishuCard).not.toHaveTextContent('流式回复')
    expect(feishuCard).toHaveTextContent('文转图')
    expect(qqCard).toHaveTextContent('拟人分段')
    expect(qqCard).not.toHaveTextContent('流式回复')
    expect(qqCard).toHaveTextContent('文转图')
  })

  it('offers all 13 platforms with brand icons in the showcase and selector', async () => {
    const user = userEvent.setup()
    vi.mocked(api.imSnapshot).mockResolvedValueOnce({ channels: [], pairings: [] })
    render(<ImChannelsTab lang="en" />)

    const discord = await screen.findByRole('button', { name: 'Discord Gateway WSS' })
    const cards = [
      ['Feishu / Lark QR Setup', 'Feishu', 'feishu.png'],
      ['WeCom Streaming', 'WeCom', 'wecom.png'],
      ['WeChat (Personal) QR Setup', 'WeChat', 'wechat.svg'],
      ['QQ Bot QR Setup', 'QQ', 'qq.svg'],
      ['Telegram Streaming', 'Telegram', 'telegram.svg'],
      ['DingTalk Stream WSS', 'DingTalk', 'dingtalk.svg'],
      ['Discord Gateway WSS', 'Discord', 'discord.svg'],
      ['Slack Streaming', 'Slack', 'slack.svg'],
      ['QQ (OneBot v11) OneBot v11 WS', 'OneBot', 'onebot.png'],
      ['KOOK Gateway WSS', 'KOOK', 'kook.png'],
      ['Mattermost WebSocket v4', 'Mattermost', 'mattermost.svg'],
      ['Matrix Client-Server v3', 'Matrix', 'matrix.svg'],
      ['iMessage (macOS) macOS Messages', 'iMessage', 'imessage.svg'],
    ]
    for (const [name, , icon] of cards) {
      const card = screen.getByRole('button', { name })
      expect(card).toBeEnabled()
      expect(card.querySelector('img')?.getAttribute('src')?.split('/').pop()).toBe(icon)
    }
    expect(screen.getByText(/^All 13 platforms/)).toBeInTheDocument()
    await user.click(discord)
    const dialog = within(screen.getByRole('dialog', { name: 'Connect IM Channel' }))
    for (const [, name, icon] of cards) {
      const option = dialog.getByRole('button', { name, pressed: name === 'Discord' })
      expect(option.querySelector('img')?.getAttribute('src')?.split('/').pop()).toBe(icon)
    }
    expect(screen.getByLabelText('Bot Token')).toBeInTheDocument()
  })

  it('offers all 13 quick-add chips when a Bot has no IM channels', async () => {
    const user = userEvent.setup()
    render(<BotImSection botId="bot_other" lang="zh" />)

    const dingtalk = await screen.findByRole('button', { name: '+ 钉钉' })
    for (const label of ['飞书', '企微', '微信', 'QQ', 'TG', 'Discord', 'Slack', 'OneBot', 'KOOK', 'Mattermost', 'Matrix', 'iMessage']) {
      expect(screen.getByRole('button', { name: `+ ${label}` })).toBeEnabled()
    }
    expect(screen.getByText(/^此 Bot 支持接入 13 大平台/)).toBeInTheDocument()
    await user.click(dingtalk)
    expect(screen.getByRole('button', { name: '钉钉', pressed: true })).toBeInTheDocument()
    expect(screen.getByLabelText('Client ID (AppKey)')).toBeInTheDocument()
  })

  it.each<{
    name: string
    platform: ImPlatform
    fields: [label: string, value: string][]
    secrets: ImChannelSecrets
    options: ImPlatformOptions
  }>([
    {
      name: 'Slack',
      platform: 'slack',
      fields: [['Bot Token (xoxb-...)', ' xoxb-test '], ['App-Level Token (xapp-...)', ' xapp-test ']],
      secrets: { botToken: 'xoxb-test', appToken: 'xapp-test' },
      options: { stripTrailingPeriod: false },
    },
    {
      name: 'OneBot',
      platform: 'onebot',
      fields: [['OneBot v11 WebSocket URL', ' ws://127.0.0.1:3001 ']],
      secrets: {},
      options: { serverUrl: 'ws://127.0.0.1:3001', stripTrailingPeriod: true },
    },
    {
      name: 'KOOK',
      platform: 'kook',
      fields: [['Bot Token', 'kook-test']],
      secrets: { botToken: 'kook-test' },
      options: { stripTrailingPeriod: false },
    },
    {
      name: 'Mattermost',
      platform: 'mattermost',
      fields: [['Server URL', ' https://chat.example.com '], ['Bot Token', 'mattermost-test']],
      secrets: { botToken: 'mattermost-test' },
      options: { serverUrl: 'https://chat.example.com', stripTrailingPeriod: false },
    },
    {
      name: 'Matrix',
      platform: 'matrix',
      fields: [['Homeserver URL', 'https://matrix.org'], ['Access Token', 'matrix-test']],
      secrets: { botToken: 'matrix-test' },
      options: { serverUrl: 'https://matrix.org', stripTrailingPeriod: false },
    },
    {
      name: 'iMessage',
      platform: 'imessage',
      fields: [['chat.db Path (Optional)', ' ~/Library/Messages/custom.db ']],
      secrets: {},
      options: { imessageDbPath: '~/Library/Messages/custom.db', imessageService: 'SMS', stripTrailingPeriod: true },
    },
  ])('tests and creates $name with its connection settings', async ({ name, platform, fields, secrets, options }) => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="en" />)

    await user.click(await screen.findByRole('button', { name: 'Add Channel' }))
    await user.click(screen.getByRole('button', { name }))
    const test = screen.getByRole('button', { name: 'Test Connection' })
    const save = screen.getByRole('button', { name: 'Create Channel' })
    if (platform === 'imessage') {
      expect(screen.getByText(/grant Kivio Full Disk Access.*under Automation/)).toBeInTheDocument()
      const service = screen.getByRole('button', { name: 'Send Service' })
      expect(service).toHaveTextContent('iMessage')
      await user.click(service)
      await user.click(screen.getByRole('option', { name: 'SMS' }))
      expect(screen.queryByLabelText(/token/i)).not.toBeInTheDocument()
    }
    for (const [label, value] of fields.slice(0, -1)) {
      await user.type(screen.getByLabelText(label), value)
    }
    const [lastLabel, lastValue] = fields[fields.length - 1]
    if (platform !== 'imessage') {
      await user.click(test)
      expect(screen.getByText(`Enter ${platform === 'onebot' ? 'a valid' : 'your'} ${lastLabel}`, { exact: false })).toBeInTheDocument()
      expect(api.imTestChannel).not.toHaveBeenCalled()
      await user.click(save)
      expect(screen.getByRole('alert')).toHaveTextContent(lastLabel)
      expect(mockCreateChannel).not.toHaveBeenCalled()
    }
    await user.type(screen.getByLabelText(lastLabel), lastValue)

    const payload = expect.objectContaining({
      platform,
      secrets,
      platformOptions: expect.objectContaining(options),
    })
    await user.click(test)
    expect(await screen.findByText('Connection successful')).toBeInTheDocument()
    expect(api.imTestChannel).toHaveBeenCalledWith(payload)
    await user.click(save)
    expect(mockCreateChannel).toHaveBeenCalledWith(payload)
  })

  it('preserves Slack’s saved bot token when testing and rotating its app token', async () => {
    const user = userEvent.setup()
    const channel = { ...SAMPLE_SNAPSHOT.channels[0], platform: 'slack' } satisfies ImSnapshot['channels'][number]
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} editing={channel} onClose={() => {}} />)

    const botToken = screen.getByLabelText('Bot Token (xoxb-...)')
    expect(botToken).toHaveValue('')
    expect(botToken).toHaveAttribute('placeholder', 'Saved, leave blank to keep')
    await user.type(screen.getByLabelText('App-Level Token (xapp-...)'), 'xapp-rotated')
    await user.click(screen.getByRole('button', { name: 'Test Connection' }))
    expect(await screen.findByText('Connection successful')).toBeInTheDocument()
    expect(api.imTestChannel).toHaveBeenCalledWith(expect.objectContaining({
      channelId: channel.id,
      platform: 'slack',
      secrets: { appToken: 'xapp-rotated' },
    }))
    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))
    expect(mockUpdateChannel).toHaveBeenCalledWith(channel.id, expect.objectContaining({
      secrets: { appToken: 'xapp-rotated' },
    }))
  })

  it('restores iMessage settings without saved credentials and clears a custom database path', async () => {
    const user = userEvent.setup()
    const channel = {
      ...SAMPLE_SNAPSHOT.channels[0],
      platform: 'imessage',
      hasCredentials: false,
      platformOptions: { imessageService: 'SMS', imessageDbPath: '/tmp/chat.db', stripTrailingPeriod: false },
    } satisfies ImSnapshot['channels'][number]
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} editing={channel} onClose={() => {}} />)

    expect(screen.getByRole('button', { name: 'Send Service' })).toHaveTextContent('SMS')
    await user.click(screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' }))
    expect(screen.getByRole('switch', { name: 'Remove Trailing Periods' })).not.toBeChecked()
    const path = screen.getByLabelText('chat.db Path (Optional)')
    expect(path).toHaveValue('/tmp/chat.db')
    await user.clear(path)
    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))
    expect(mockUpdateChannel).toHaveBeenCalledWith(channel.id, expect.objectContaining({
      secrets: undefined,
      platformOptions: expect.objectContaining({
        imessageService: 'SMS',
        imessageDbPath: undefined,
        stripTrailingPeriod: false,
      }),
    }))
  })

  it('shows the automatic text-to-image badge on OneBot and iMessage cards', async () => {
    vi.mocked(api.imSnapshot).mockResolvedValueOnce({
      pairings: [],
      channels: [
        { ...SAMPLE_SNAPSHOT.channels[0], platform: 'onebot', displayName: 'Personal QQ', platformOptions: {} },
        { ...SAMPLE_SNAPSHOT.channels[1], platform: 'imessage', displayName: 'Messages', platformOptions: { t2iMode: 'auto' } },
      ],
    })
    render(<ImChannelsTab lang="en" />)

    for (const name of ['Personal QQ', 'Messages']) {
      const heading = await screen.findByRole('heading', { name })
      expect(heading.closest('article')).toHaveTextContent('Text-to-Image')
    }
  })

  it('creates a DingTalk channel with its Client ID, Client Secret, and default transcription', async () => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="en" />)

    await user.click(await screen.findByRole('button', { name: 'Add Channel' }))
    await user.click(screen.getByRole('button', { name: 'DingTalk' }))
    await user.type(screen.getByLabelText('Client ID (AppKey)'), 'ding-client')
    await user.type(screen.getByLabelText('Client Secret (AppSecret)'), 'ding-secret')
    expect(screen.getByRole('switch', { name: 'Transcribe incoming voice messages (STT)' })).toBeChecked()
    expect(screen.getByLabelText('STT model (optional)')).toHaveValue('')
    await user.click(screen.getByRole('button', { name: 'Create Channel' }))

    expect(mockCreateChannel).toHaveBeenCalledWith(expect.objectContaining({
      platform: 'dingtalk',
      secrets: { appId: 'ding-client', appSecret: 'ding-secret' },
      platformOptions: expect.objectContaining({ sttEnabled: true, sttModel: undefined }),
    }))
  })

  it('creates a Discord channel with its own bot token and a transcription model override', async () => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="en" />)

    await user.click(await screen.findByRole('button', { name: 'Add Channel' }))
    await user.click(screen.getByRole('button', { name: 'Telegram' }))
    await user.type(screen.getByLabelText('Bot Token'), 'telegram-token')
    await user.click(screen.getByRole('button', { name: 'Discord' }))
    const token = screen.getByLabelText('Bot Token')
    expect(token).toHaveValue('')
    await user.type(token, 'discord-token')
    const model = screen.getByLabelText('STT model (optional)')
    expect(model).toHaveAttribute('placeholder', 'whisper-1')
    await user.type(model, '  whisper-custom  ')
    await user.click(screen.getByRole('button', { name: 'Create Channel' }))

    expect(mockCreateChannel).toHaveBeenCalledWith(expect.objectContaining({
      platform: 'discord',
      secrets: { botToken: 'discord-token' },
      platformOptions: expect.objectContaining({ sttEnabled: true, sttModel: 'whisper-custom' }),
    }))
  })

  it('preserves typed fields and the active QR across a bots-changed event', async () => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="en" />)
    await user.click(await screen.findByRole('button', { name: 'Add Channel' }))
    await user.click(screen.getByRole('button', { name: 'QR Auto-Setup' }))
    expect(await screen.findByRole('img', { name: 'Test QR code' })).toBeInTheDocument()
    await user.type(screen.getByPlaceholderText('e.g. Feishu / Lark'), 'My channel')
    await user.type(screen.getByPlaceholderText('App ID (cli_...)'), 'cli_manual')

    act(() => emitBotsChanged?.({ bots: [{ ...SAMPLE_BOTS[0], name: 'Renamed Bot' }] }))

    expect(screen.getByRole('button', { name: 'Assigned Bot' })).toHaveTextContent('Renamed Bot')
    expect(screen.getByPlaceholderText('e.g. Feishu / Lark')).toHaveValue('My channel')
    expect(screen.getByLabelText('App ID', { exact: true })).toHaveValue('cli_manual')
    expect(screen.getByRole('img', { name: 'Test QR code' })).toBeInTheDocument()
  })

  it('waits for a slow QR poll and never polls the confirmed session again', async () => {
    vi.useFakeTimers()
    try {
      let confirmPoll: (result: ImQrPollResult) => void = () => {
        throw new Error('QR polling has not started')
      }
      mockPollFeishuQr.mockImplementationOnce(() => new Promise<ImQrPollResult>((resolve) => {
        confirmPoll = resolve
      })).mockResolvedValue({ status: 'expired' })
      render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} onClose={() => {}} />)
      await act(async () => {
        fireEvent.click(screen.getByRole('button', { name: 'QR Auto-Setup' }))
      })
      fireEvent.change(screen.getByPlaceholderText('e.g. Feishu / Lark'), { target: { value: 'Typed during scan' } })
      await act(async () => { await vi.advanceTimersByTimeAsync(6600) })
      expect(mockPollFeishuQr).toHaveBeenCalledTimes(1)

      await act(async () => {
        confirmPoll({ status: 'confirmed', secrets: { appId: 'cli_setup', appSecret: 'secret' }, suggestedName: 'Suggested' })
        await vi.advanceTimersByTimeAsync(6600)
      })
      expect(screen.getByRole('status')).toHaveTextContent('QR scan confirmed')
      expect(screen.getByRole('status')).toHaveTextContent('Create Channel')
      expect(screen.getByLabelText('Channel Name (Optional)')).toHaveValue('Typed during scan')
      expect(mockPollFeishuQr).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  it('keeps QR and save failures visible inside the modal', async () => {
    const user = userEvent.setup()
    mockStartFeishuQr.mockRejectedValueOnce(new Error('Unable to start QR setup'))
    mockUpdateChannel.mockRejectedValueOnce(new Error('Credentials already used by another channel'))
    render(
      <ImChannelModal open lang="en" bots={SAMPLE_BOTS} editing={SAMPLE_SNAPSHOT.channels[0]} onClose={() => {}} />,
    )
    const dialog = screen.getByRole('dialog')
    await user.click(screen.getByRole('button', { name: 'QR Auto-Setup' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('Unable to start QR setup')
    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))
    const alert = await screen.findByRole('alert')
    expect(dialog).toContainElement(alert)
    expect(alert).toHaveTextContent('Credentials already used by another channel')
  })

  it('opens the affected WeChat channel with a re-login warning', async () => {
    const user = userEvent.setup()
    const [feishu, wechat] = SAMPLE_SNAPSHOT.channels
    const expiredWechat = {
      ...wechat,
      health: { ...wechat.health, status: 'error' as const, lastError: 'Session expired (errcode=-14)' },
    }
    render(<ImChannelsTab lang="en" />)
    await screen.findByText(wechat.displayName)
    act(() => emitImChanged?.({ ...SAMPLE_SNAPSHOT, channels: [feishu, expiredWechat] }))

    await user.click(screen.getByRole('button', { name: 'Scan again' }))
    expect(screen.getByRole('dialog', { name: 'Edit IM Channel' })).toHaveTextContent('Session expired (errcode=-14)')
    expect(screen.getByLabelText('Channel Name (Optional)')).toHaveValue(wechat.displayName)
    const segmentation = screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' })
    expect(segmentation).toBeChecked()
    await user.click(segmentation)
    expect(segmentation).not.toBeChecked()
    expect(screen.queryByText('WeChat iLink token ready')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))
    expect(mockUpdateChannel).toHaveBeenCalledWith(wechat.id, expect.objectContaining({
      platformOptions: expect.objectContaining({ segmentedReply: false }),
    }))
  })

  it('counts down pairing requests and removes the approval action when the code expires', async () => {
    vi.useFakeTimers()
    try {
      render(<ImChannelsTab lang="en" />)
      act(() => emitImChanged?.({
        ...SAMPLE_SNAPSHOT,
        pairings: [{ ...SAMPLE_SNAPSHOT.pairings[0], expiresAt: Math.floor(Date.now() / 1000) + 63 }],
      }))
      expect(screen.getByText('2 min left')).toBeInTheDocument()
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
      expect(screen.getByText('1 min left')).toBeInTheDocument()
      await act(async () => { await vi.advanceTimersByTimeAsync(33_000) })
      expect(screen.queryByRole('button', { name: 'Approve' })).not.toBeInTheDocument()
    } finally {
      vi.useRealTimers()
    }
  })

  it('shows group and proactive controls only on platforms that support them', async () => {
    const user = userEvent.setup()
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} onClose={() => {}} />)
    await user.type(screen.getByPlaceholderText('App ID (cli_...)'), 'cli_feishu')
    await user.click(screen.getByRole('button', { name: 'QQ' }))
    expect(screen.queryByLabelText('Proactive push', { exact: true })).not.toBeInTheDocument()
    expect(screen.getByLabelText('App ID', { exact: true })).toHaveValue('')
    expect(screen.getByRole('button', { name: 'Group Chat Policy' })).toBeInTheDocument()
    await user.click(screen.getByText('Group Context & Safety'))
    expect(screen.getByRole('spinbutton', { name: 'Group Context Window' })).toHaveValue(15)
    expect(screen.getByRole('switch', { name: 'Ignore @Everyone' })).toBeChecked()

    await user.click(screen.getByRole('button', { name: 'WeChat' }))
    expect(screen.queryByRole('button', { name: 'Group Chat Policy' })).not.toBeInTheDocument()
    expect(screen.queryByRole('spinbutton', { name: 'Group Context Window' })).not.toBeInTheDocument()
    expect(screen.queryByRole('switch', { name: 'Ignore @Everyone' })).not.toBeInTheDocument()
    expect(screen.getByRole('spinbutton', { name: 'Rate Limit per Minute' })).toHaveValue(20)
    expect(screen.getByLabelText('Proactive push', { exact: true })).toBeInTheDocument()
  })

  it('creates a channel with Stage 2 defaults and follows the platform until segmentation is set', async () => {
    const user = userEvent.setup()
    render(<ImChannelsTab lang="en" />)
    await user.click(await screen.findByRole('button', { name: 'Add Channel' }))
    const segmentation = screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' })
    const feishu = screen.getByRole('button', { name: 'Feishu' })
    const wechat = screen.getByRole('button', { name: 'WeChat' })

    expect(screen.getByRole('button', { name: 'Session Routing' })).toHaveTextContent('Smart (DM Home / Group Topic)')
    expect(screen.getByRole('switch', { name: 'Conversational IM Style' })).toBeChecked()
    expect(screen.getByRole('button', { name: 'Rapid-Message Coalescing' })).toHaveTextContent('1.5s (Recommended)')
    expect(screen.getByRole('switch', { name: 'Acknowledgment & Typing Indicators' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Long-Running Tool Status' })).toBeChecked()
    expect(screen.getByRole('button', { name: 'Local Text-to-Image (T2I)' })).toHaveTextContent('Auto')
    expect(screen.getByRole('spinbutton', { name: 'Text-to-Image Threshold' })).toHaveValue(320)
    expect(screen.getByText('Group Context & Safety').closest('details')).not.toHaveAttribute('open')
    expect(segmentation).not.toBeChecked()
    await user.click(wechat)
    expect(segmentation).toBeChecked()
    await user.click(feishu)
    expect(segmentation).not.toBeChecked()
    await user.click(wechat)
    await user.click(segmentation)
    await user.click(feishu)
    await user.click(wechat)
    expect(segmentation).not.toBeChecked()

    await user.click(feishu)
    await user.type(screen.getByLabelText('App ID', { exact: true }), 'cli_manual')
    await user.type(screen.getByLabelText('App Secret', { exact: true }), 'manual_secret')
    await user.click(screen.getByRole('button', { name: 'Create Channel' }))
    expect(mockCreateChannel).toHaveBeenCalledWith(expect.objectContaining({
      platform: 'feishu',
      sessionRouting: 'smart',
      platformOptions: {
        feishuDomain: 'feishu',
        conversationalStyle: true,
        segmentedReply: false,
        debounceMs: 1500,
        preAckEmoji: true,
        showToolStatus: true,
        realtimeSegmenting: true,
        stripTrailingPeriod: false,
        t2iMode: 'auto',
        t2iWordThreshold: 320,
        groupContextWindow: 15,
        ignoreAtAll: true,
        rateLimitPerMin: 20,
        blockedSenders: [],
        sttEnabled: true,
      },
    }))
  })

  it('follows the platform punctuation default until explicitly overridden during creation', async () => {
    const user = userEvent.setup()
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} onClose={() => {}} />)
    const periodToggle = () => screen.getByRole('switch', { name: 'Remove Trailing Periods' })

    expect(screen.queryByRole('switch', { name: 'Remove Trailing Periods' })).not.toBeInTheDocument()
    await user.click(screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' }))
    expect(periodToggle()).not.toBeChecked()
    await user.click(screen.getByRole('button', { name: 'QQ' }))
    expect(periodToggle()).toBeChecked()
    await user.click(screen.getByRole('button', { name: 'Feishu' }))
    expect(periodToggle()).not.toBeChecked()
    await user.click(screen.getByRole('button', { name: 'QQ' }))
    await user.click(periodToggle())
    await user.click(screen.getByRole('button', { name: 'WeChat' }))
    expect(periodToggle()).not.toBeChecked()
  })

  it('loads and saves the effective conversation defaults for a legacy WeChat channel', async () => {
    const user = userEvent.setup()
    const channel = SAMPLE_SNAPSHOT.channels[1]
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} editing={channel} onClose={() => {}} />)

    expect(screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Send Bubbles as Generated' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Remove Trailing Periods' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Transcribe incoming voice messages (STT)' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Acknowledgment & Typing Indicators' })).toBeChecked()
    expect(screen.getByRole('switch', { name: 'Long-Running Tool Status' })).toBeChecked()
    expect(screen.getByRole('button', { name: 'Local Text-to-Image (T2I)' })).toHaveTextContent('Auto')
    expect(screen.getByRole('spinbutton', { name: 'Text-to-Image Threshold' })).toHaveValue(320)
    await user.click(screen.getByText('Group Context & Safety'))
    expect(screen.getByRole('spinbutton', { name: 'Rate Limit per Minute' })).toHaveValue(20)
    expect(screen.getByRole('textbox', { name: 'Wake Prefix' })).toHaveValue('')
    expect(screen.getByRole('textbox', { name: 'Blocked Senders' })).toHaveValue('')

    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))
    expect(mockUpdateChannel).toHaveBeenCalledWith(channel.id, expect.objectContaining({
      platformOptions: {
        conversationalStyle: true,
        segmentedReply: true,
        debounceMs: 1500,
        preAckEmoji: true,
        showToolStatus: true,
        realtimeSegmenting: true,
        stripTrailingPeriod: true,
        t2iMode: 'auto',
        t2iWordThreshold: 320,
        groupContextWindow: 15,
        ignoreAtAll: true,
        rateLimitPerMin: 20,
        blockedSenders: [],
        sttEnabled: true,
      },
    }))
  })

  it('loads saved QQ conversation settings and includes changes in the update', async () => {
    const user = userEvent.setup()
    const channel = {
      ...SAMPLE_SNAPSHOT.channels[0],
      platform: 'qq',
      sessionRouting: 'home_chat',
      platformOptions: { qqSandbox: true, qqMarkdown: false, conversationalStyle: false, segmentedReply: true, debounceMs: 0, sttEnabled: false, sttModel: 'whisper-custom' },
    } satisfies ImSnapshot['channels'][number]
    render(<ImChannelModal open lang="en" bots={SAMPLE_BOTS} editing={channel} onClose={() => {}} />)
    const routing = screen.getByRole('button', { name: 'Session Routing' })
    const style = screen.getByRole('switch', { name: 'Conversational IM Style' })
    const segmentation = screen.getByRole('switch', { name: 'Human-like Multi-Bubble Replies' })
    const coalescing = screen.getByRole('button', { name: 'Rapid-Message Coalescing' })
    const markdown = screen.getByRole('switch', { name: 'Native Markdown' })
    const periodToggle = screen.getByRole('switch', { name: 'Remove Trailing Periods' })
    const t2iMode = screen.getByRole('button', { name: 'Local Text-to-Image (T2I)' })
    const stt = screen.getByRole('switch', { name: 'Transcribe incoming voice messages (STT)' })

    expect(routing).toHaveTextContent('Always Bot Home Chat')
    expect(style).not.toBeChecked()
    expect(segmentation).toBeChecked()
    expect(coalescing).toHaveTextContent('Off')
    expect(markdown).not.toBeChecked()
    expect(periodToggle).toBeChecked()
    expect(stt).not.toBeChecked()
    expect(screen.queryByLabelText('STT model (optional)')).not.toBeInTheDocument()
    await user.click(stt)
    expect(screen.getByLabelText('STT model (optional)')).toHaveValue('whisper-custom')
    await user.click(stt)
    expect(screen.getByText('QQ C2C streaming requires Native Markdown to be enabled.')).toBeInTheDocument()
    await user.click(markdown)
    expect(screen.getByText('QQ DMs use streaming; segmented bubbles apply to QQ groups or fallback.')).toBeInTheDocument()
    await user.click(routing)
    await user.click(screen.getByRole('option', { name: 'Always Topic per Thread' }))
    await user.click(style)
    await user.click(periodToggle)
    await user.click(screen.getByRole('switch', { name: 'Send Bubbles as Generated' }))
    await user.click(segmentation)
    expect(periodToggle).not.toBeInTheDocument()
    await user.click(coalescing)
    await user.click(screen.getByRole('option', { name: '3s' }))
    const threshold = screen.getByRole('spinbutton', { name: 'Text-to-Image Threshold' })
    await user.clear(threshold)
    await user.type(threshold, '480')
    await user.click(t2iMode)
    await user.click(screen.getByRole('option', { name: 'Always Render' }))
    expect(threshold).not.toBeInTheDocument()
    await user.click(screen.getByText('Group Context & Safety'))
    await user.type(screen.getByRole('textbox', { name: 'Wake Prefix' }), '  小K  ')
    await user.type(screen.getByRole('textbox', { name: 'Blocked Senders' }), 'qq_one, qq_two\nQQ_ONE，qq_three')
    const contextWindow = screen.getByRole('spinbutton', { name: 'Group Context Window' })
    await user.clear(contextWindow)
    await user.type(contextWindow, '99')
    const rateLimit = screen.getByRole('spinbutton', { name: 'Rate Limit per Minute' })
    await user.clear(rateLimit)
    await user.type(rateLimit, '0')
    expect(contextWindow).toHaveValue(50)
    await user.click(screen.getByRole('switch', { name: 'Ignore @Everyone' }))
    await user.click(screen.getByRole('button', { name: 'Save Configuration' }))

    expect(mockUpdateChannel).toHaveBeenCalledWith(channel.id, expect.objectContaining({
      sessionRouting: 'per_external_thread',
      platformOptions: {
        qqSandbox: true,
        qqMarkdown: true,
        conversationalStyle: true,
        segmentedReply: false,
        debounceMs: 3000,
        preAckEmoji: true,
        showToolStatus: true,
        realtimeSegmenting: false,
        stripTrailingPeriod: false,
        t2iMode: 'always',
        t2iWordThreshold: 480,
        groupContextWindow: 50,
        wakePrefix: '小K',
        ignoreAtAll: false,
        rateLimitPerMin: 0,
        blockedSenders: ['qq_one', 'qq_two', 'qq_three'],
        sttEnabled: false,
        sttModel: 'whisper-custom',
      },
    }))
  })

  it('supports QQ QR binding and creates the channel with streaming and native Markdown by default', async () => {
    vi.useFakeTimers()
    try {
      mockPollQqQr.mockResolvedValueOnce({
        status: 'confirmed',
        secrets: { appId: '102030405', appSecret: 'qq_secret_decrypted' },
        suggestedName: 'QQ 机器人 (102030405)',
      } satisfies ImQrPollResult)
      render(<ImChannelModal open lang="zh" defaultPlatform="qq" bots={SAMPLE_BOTS} onClose={() => {}} />)
      expect(screen.getByRole('switch', { name: '实时流式回复' })).toBeChecked()
      expect(screen.getByRole('switch', { name: '原生 Markdown 渲染' })).toBeChecked()

      fireEvent.click(screen.getByRole('button', { name: '一键扫码绑定' }))
      await act(async () => { await Promise.resolve() })
      expect(mockStartQqQr).toHaveBeenCalledTimes(1)
      expect(screen.getByRole('img', { name: 'QQ QR code' })).toBeInTheDocument()

      await act(async () => { await vi.advanceTimersByTimeAsync(2200) })
      expect(mockPollQqQr).toHaveBeenCalledWith('qq_session')
      expect(screen.getByLabelText('App ID', { exact: true })).toHaveValue('102030405')
      expect(screen.getByLabelText('App Secret', { exact: true })).toHaveValue('qq_secret_decrypted')

      await act(async () => { fireEvent.click(screen.getByRole('button', { name: '创建渠道' })) })
      expect(mockCreateChannel).toHaveBeenCalledWith(expect.objectContaining({
        platform: 'qq',
        secrets: { appId: '102030405', appSecret: 'qq_secret_decrypted' },
        streamReply: true,
        platformOptions: expect.objectContaining({ qqMarkdown: true }),
      }))
    } finally {
      vi.useRealTimers()
    }
  })
})
