import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { api } from '../../api/tauri'
import type { BotSummary, BotUsageReport, VaultSecretMeta } from '../../api/botContracts'
import { BotPagesPanel } from './BotPagesPanel'
import { BotSettingsPanel } from './BotSettingsPanel'
import { BotUsageSection } from './BotUsageSection'
import { BotVaultSection } from './BotVaultSection'
import { setBotsSnapshotLocal } from './botsStore'

vi.mock('../knowledgeBase', () => ({
  kbListLibraries: vi.fn(async () => []),
  onKbIndex: vi.fn(async () => () => {}),
}))

vi.mock('../../settings/public/im', () => ({
  BotImSection: () => <div data-testid="bot-im-section" />,
}))

vi.mock('./BotRuntimeFields', () => ({
  BotRuntimeFields: () => <div data-testid="bot-runtime-fields" />,
}))

vi.mock('../HtmlFrame', () => ({
  HtmlFrame: ({ src, title, onSendPrompt }: { src: string | null; title?: string; onSendPrompt?: (p: string) => void }) => (
    <div data-testid="html-frame" data-src={src ?? ''} data-title={title ?? ''}>
      <button type="button" onClick={() => onSendPrompt?.('refresh page')}>
        Trigger prompt
      </button>
    </div>
  ),
}))

vi.mock('../../components/dialogQueue', () => ({
  confirmDialog: vi.fn(async () => true),
}))

vi.mock('../../api/tauri', () => ({
  isTauriRuntime: () => true,
  api: {
    botsGetSnapshot: vi.fn(async () => ({ bots: [] })),
    botsUpdate: vi.fn(async () => ({})),
    botsDelete: vi.fn(async () => ({ success: true })),
    botsRunTidyUpNow: vi.fn(async () => ({})),
    botsGetUsage: vi.fn(),
    botsVaultList: vi.fn(async () => []),
    botsVaultUpsert: vi.fn(),
    botsVaultDelete: vi.fn(async () => {}),
    botsListPages: vi.fn(async () => []),
    botsOpenPagePreview: vi.fn(),
    botsOpenPageInBrowser: vi.fn(async () => {}),
    botsDeletePage: vi.fn(async () => {}),
    releaseHtmlPreview: vi.fn(async () => {}),
    openLocalFile: vi.fn(async () => {}),
    onBotsChanged: vi.fn(async () => () => {}),
  },
}))

function makeBot(overrides: Partial<BotSummary> = {}): BotSummary {
  return {
    id: 'bot_alpha',
    slug: 'alpha',
    name: '阿尔法',
    avatar: { kind: 'mascot', id: 'seahorse' },
    color: '#1d6bf0',
    homeConversationId: 'conv_home_alpha',
    runtime: {
      followDefault: false,
      agentRuntime: { kind: 'builtin' },
    },
    inheritGlobalL1: true,
    knowledgeBaseIds: [],
    paused: false,
    firstRun: false,
    tidyUp: {
      enabled: true,
      every: 'night',
      consecutiveFailures: 0,
    },
    itemsStaleDays: 5,
    itemsSeenEventId: 0,
    toolPolicy: {
      approvalPolicy: 'inherit',
      gateIrreversibleActions: true,
      allowedTools: ['native:write'],
    },
    sortOrder: 0,
    createdAt: 1700000000,
    updatedAt: 1700000000,
    homePath: '/tmp/bots/alpha',
    needsYouCount: 0,
    workingCount: 0,
    waitingCount: 0,
    unseenItemActivity: false,
    ...overrides,
  }
}

describe('Bot Upgrades UI', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    const bot = makeBot()
    setBotsSnapshotLocal({ bots: [bot] })
    vi.mocked(api.botsGetSnapshot).mockResolvedValue({ bots: [bot] })
    vi.mocked(api.botsGetUsage).mockResolvedValue({
      botId: 'bot_alpha',
      days: 7,
      total: {
        inputTokens: 12000,
        cachedInputTokens: 36000,
        outputTokens: 4000,
        totalTokens: 52000,
        costUsd: 0.42,
        requestCount: 15,
        cacheHitRate: 0.75,
      },
      scheduled: {
        inputTokens: 4000,
        cachedInputTokens: 12000,
        outputTokens: 1000,
        totalTokens: 17000,
        costUsd: 0.12,
        requestCount: 5,
        cacheHitRate: 0.75,
      },
      interactive: {
        inputTokens: 8000,
        cachedInputTokens: 24000,
        outputTokens: 3000,
        totalTokens: 35000,
        costUsd: 0.3,
        requestCount: 10,
        cacheHitRate: 0.75,
      },
      routineRunsTotal: 8,
      routineRunsFailed: 1,
      routineRunsSilent: 3,
    } satisfies BotUsageReport)
  })

  it('saves per-bot approval policy, irreversible gate toggle, and revokes allowed tools', async () => {
    render(<BotSettingsPanel botId="bot_alpha" active lang="zh" />)

    // Toggle irreversible gate
    const gateToggle = await screen.findByLabelText('不可逆外部操作强制确认')
    fireEvent.click(gateToggle)
    await waitFor(() => {
      expect(api.botsUpdate).toHaveBeenCalledWith('bot_alpha', {
        toolPolicy: {
          approvalPolicy: 'inherit',
          gateIrreversibleActions: false,
          allowedTools: ['native:write'],
        },
      })
    })

    // Revoke allowed tool chip
    const revokeBtn = screen.getByLabelText('撤销放行 native:write')
    fireEvent.click(revokeBtn)
    await waitFor(() => {
      expect(api.botsUpdate).toHaveBeenCalledWith('bot_alpha', {
        toolPolicy: {
          approvalPolicy: 'inherit',
          gateIrreversibleActions: true,
          allowedTools: [],
        },
      })
    })
  })

  it('renders Bot usage metrics & switches between 7d and 30d windows', async () => {
    render(<BotUsageSection botId="bot_alpha" active lang="zh" />)

    expect(await screen.findByText('$0.42')).toBeVisible()
    expect(screen.getByText('75%')).toBeVisible()
    expect(screen.getByText('静默跳过 3')).toBeVisible()

    fireEvent.click(screen.getByRole('tab', { name: '30 天' }))
    await waitFor(() => {
      expect(api.botsGetUsage).toHaveBeenCalledWith('bot_alpha', 30)
    })
  })

  it('manages local vault secrets without echoing plaintext and toggles per-bot grants', async () => {
    const savedSecret: VaultSecretMeta = {
      id: 'sec_1',
      name: 'NOTION_API_KEY',
      description: 'Read team docs',
      maskedPreview: '••••9f2a',
      allowedBotIds: ['bot_alpha'],
      createdAt: 1700000000,
      updatedAt: 1700000000,
    }
    vi.mocked(api.botsVaultList)
      .mockResolvedValueOnce([])
      .mockResolvedValueOnce([savedSecret])
    vi.mocked(api.botsVaultUpsert).mockResolvedValue(savedSecret)

    render(<BotVaultSection botId="bot_alpha" active lang="zh" />)

    fireEvent.click(await screen.findByRole('button', { name: '添加凭据' }))
    fireEvent.change(screen.getByLabelText('凭据句柄名'), { target: { value: 'notion_api_key' } })
    fireEvent.change(screen.getByLabelText('凭据密文'), { target: { value: 'secret_live_12349f2a' } })
    fireEvent.change(screen.getByLabelText('凭据说明'), { target: { value: 'Read team docs' } })
    fireEvent.click(screen.getByRole('button', { name: '保存凭据' }))

    await waitFor(() => {
      expect(api.botsVaultUpsert).toHaveBeenCalledWith({
        id: null,
        name: 'NOTION_API_KEY',
        value: 'secret_live_12349f2a',
        description: 'Read team docs',
        allowedBotIds: ['bot_alpha'],
      })
    })

    expect(await screen.findByText('KIVIO_SECRET_NOTION_API_KEY')).toBeVisible()
    expect(screen.getByText('••••9f2a')).toBeVisible()
    expect(screen.queryByText(/secret_live_12349f2a/)).toBeNull()
  })

  it('renders Bot Named Pages inside HtmlFrame and supports prompt pass-through', async () => {
    const onSendPrompt = vi.fn()
    vi.mocked(api.botsListPages).mockResolvedValue([
      {
        id: 'pg_1',
        botId: 'bot_alpha',
        slug: 'daily-brief',
        title: '每日概览',
        height: 480,
        revision: 3,
        updatedAt: Math.floor(Date.now() / 1000) - 30,
      },
    ])
    vi.mocked(api.botsOpenPagePreview).mockResolvedValue({
      id: 'prev_1',
      url: 'http://127.0.0.1:43210/preview/prev_1',
      slug: 'daily-brief',
      title: '每日概览',
      height: 480,
      revision: 3,
      updatedAt: Math.floor(Date.now() / 1000) - 30,
    })

    render(<BotPagesPanel botId="bot_alpha" active lang="zh" onSendPrompt={onSendPrompt} />)

    await waitFor(() => {
      expect(screen.getByTestId('html-frame')).toHaveAttribute(
        'data-src',
        'http://127.0.0.1:43210/preview/prev_1',
      )
    })
    expect(screen.getByTestId('html-frame')).toHaveAttribute('data-title', '每日概览')

    fireEvent.click(screen.getByRole('button', { name: 'Trigger prompt' }))
    expect(onSendPrompt).toHaveBeenCalledWith('refresh page')
  })

  it('releases stale preview responses when switching Bot pages rapidly', async () => {
    let resolveFirst!: (val: { id: string; url: string; slug: string; title: string; height: number; revision: number; updatedAt: number }) => void
    const firstPromise = new Promise<{ id: string; url: string; slug: string; title: string; height: number; revision: number; updatedAt: number }>((resolve) => {
      resolveFirst = resolve
    })
    vi.mocked(api.botsListPages).mockResolvedValue([
      { id: 'pg_1', botId: 'bot_alpha', slug: 'first', title: '看板一', height: 400, revision: 1, updatedAt: 1700000000 },
      { id: 'pg_2', botId: 'bot_alpha', slug: 'second', title: '看板二', height: 400, revision: 1, updatedAt: 1700000001 },
    ])
    vi.mocked(api.botsOpenPagePreview)
      .mockImplementationOnce(() => firstPromise)
      .mockResolvedValueOnce({
        id: 'prev_second',
        url: 'http://127.0.0.1:43210/preview/prev_second',
        slug: 'second',
        title: '看板二',
        height: 400,
        revision: 1,
        updatedAt: 1700000001,
      })

    render(<BotPagesPanel botId="bot_alpha" active lang="zh" />)
    fireEvent.click(await screen.findByRole('tab', { name: /看板二/ }))

    await waitFor(() => {
      expect(screen.getByTestId('html-frame')).toHaveAttribute(
        'data-src',
        'http://127.0.0.1:43210/preview/prev_second',
      )
    })

    resolveFirst({
      id: 'prev_first_stale',
      url: 'http://127.0.0.1:43210/preview/prev_first_stale',
      slug: 'first',
      title: '看板一',
      height: 400,
      revision: 1,
      updatedAt: 1700000000,
    })

    await waitFor(() => {
      expect(api.releaseHtmlPreview).toHaveBeenCalledWith('prev_first_stale')
    })
    expect(screen.getByTestId('html-frame')).toHaveAttribute(
      'data-src',
      'http://127.0.0.1:43210/preview/prev_second',
    )
  })
})
