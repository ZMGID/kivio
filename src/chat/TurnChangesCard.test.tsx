import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { LangContext } from '../components/i18n'
import { MessageBubble } from './MessageBubble'
import { DiffView } from './dock/DiffView'
import { onDockDiffPreviewRequest, type DockDiffPayload } from './dock/dockPreview'
import { clearTurnPatchCache, resolveTurnChanges } from './turnChanges'
import type { ChatMessage } from './types'

const getTurnDiffMock = vi.fn<(conversationId: string, diffId: string) => Promise<string>>()

vi.mock('./api', async () => {
  const actual = await vi.importActual<typeof import('./api')>('./api')
  return {
    ...actual,
    chatApi: {
      ...actual.chatApi,
      getTurnDiff: (conversationId: string, diffId: string) => getTurnDiffMock(conversationId, diffId),
    },
  }
})

function buildAssistantMessage(overrides: Partial<ChatMessage> = {}): ChatMessage {
  return {
    id: 'msg-turn-diff-1',
    role: 'assistant',
    content: 'Updated the model picker icon.',
    timestamp: 1_700_000_000,
    stream_outcome: 'completed',
    ...overrides,
  }
}

beforeEach(() => {
  clearTurnPatchCache()
  getTurnDiffMock.mockReset()
})

afterEach(() => {
  cleanup()
})

describe('resolveTurnChanges', () => {
  it('suppresses tool-call fallback when persisted turn_diff reports 0 net changed files', () => {
    const message = buildAssistantMessage({
      turn_diff: {
        totalFiles: 0,
        additions: 0,
        deletions: 0,
        files: [],
        truncated: false,
      },
      tool_calls: [
        {
          id: 'tc-1',
          name: 'edit',
          status: 'completed',
          arguments: { path: 'src/reverted.ts', old_string: 'a', new_string: 'b' },
        },
      ],
    })
    expect(resolveTurnChanges(message)).toBeNull()
  })

  it('aggregates multiple tool-call mutations per file and cancels create+delete in fallback mode', () => {
    const message = buildAssistantMessage({
      tool_calls: [
        {
          id: 'tc-1',
          name: 'write',
          status: 'completed',
          structured_content: {
            ok: true,
            operation: 'create',
            files: [{ path: 'src/temp.ts', operation: 'create', additions: 5, removals: 0, diff: '@@ -0,0 +1,5 @@\n+temp' }],
          },
        },
        {
          id: 'tc-2',
          name: 'delete',
          status: 'completed',
          arguments: { path: 'src/temp.ts' },
        },
        {
          id: 'tc-3',
          name: 'Edit',
          status: 'completed',
          arguments: { file_path: 'src/chat/Picker.tsx', old_string: 'old1\nold2', new_string: 'new1\nnew2\nnew3' },
        },
        {
          id: 'tc-4',
          name: 'Edit',
          status: 'completed',
          arguments: { file_path: 'src/chat/Picker.tsx', old_string: 'old3', new_string: 'new4' },
        },
      ],
    })
    const view = resolveTurnChanges(message)
    expect(view).not.toBeNull()
    expect(view!.totalFiles).toBe(1)
    expect(view!.files[0]).toMatchObject({
      path: 'src/chat/Picker.tsx',
      basename: 'Picker.tsx',
      directory: 'src/chat',
      additions: 4,
      deletions: 3,
    })
    expect(view!.fallbackPatch).toContain('diff --git a/src/chat/Picker.tsx b/src/chat/Picker.tsx')
  })
})

describe('TurnChangesCard inside MessageBubble', () => {
  const sampleSummary = {
    totalFiles: 1,
    additions: 20,
    deletions: 8,
    files: [
      {
        path: 'src/chat/AgentModelPicker.tsx',
        status: 'M',
        additions: 20,
        deletions: 8,
        binary: false,
      },
    ],
    truncated: false,
    diffId: 'turndiff-12345678-1234-4234-8234-123456789abc',
  }

  it('hides the card while streaming and shows it after settling above the message meta bar', () => {
    const message = buildAssistantMessage({ turn_diff: sampleSummary })
    const { rerender } = render(
      <LangContext.Provider value="en">
        <MessageBubble message={message} conversationId="conv_1" messageStreaming />
      </LangContext.Provider>,
    )
    expect(screen.queryByText('1 file changed')).not.toBeInTheDocument()

    rerender(
      <LangContext.Provider value="en">
        <MessageBubble message={message} conversationId="conv_1" messageStreaming={false} />
      </LangContext.Provider>,
    )
    expect(screen.getByText('1 file changed')).toBeInTheDocument()
    expect(screen.getByText('+20')).toBeInTheDocument()
    expect(screen.getByText('-8')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Review' })).toBeInTheDocument()
  })

  it('expands changed files inline and opens RightDock diff review for full turn or focused file', async () => {
    const patch = [
      'diff --git a/src/chat/AgentModelPicker.tsx b/src/chat/AgentModelPicker.tsx',
      '--- a/src/chat/AgentModelPicker.tsx',
      '+++ b/src/chat/AgentModelPicker.tsx',
      '@@ -1,1 +1,1 @@',
      '-before',
      '+after',
    ].join('\n')
    getTurnDiffMock.mockResolvedValue(patch)

    const received: DockDiffPayload[] = []
    const unsubscribe = onDockDiffPreviewRequest((payload) => received.push(payload))

    try {
      const message = buildAssistantMessage({ id: 'msg-expand-1', turn_diff: sampleSummary })
      render(
        <LangContext.Provider value="en">
          <MessageBubble message={message} conversationId="conv_1" />
        </LangContext.Provider>,
      )

      // Click Review button on header
      fireEvent.click(screen.getByRole('button', { name: 'Review' }))
      await waitFor(() => expect(received).toHaveLength(1))
      expect(getTurnDiffMock).toHaveBeenCalledTimes(1)
      expect(received[0]).toEqual({
        title: 'Review · 1 file changed',
        patch,
        truncated: false,
        focusPath: undefined,
        conversationId: 'conv_1',
      })

      // Expand file list inline and click file row -> uses cached patch and sets focusPath
      fireEvent.click(screen.getByRole('button', { name: /1 file changed/i }))
      const fileButton = await screen.findByRole('button', { name: /AgentModelPicker\.tsx/i })
      expect(screen.getByText('src/chat')).toBeInTheDocument()
      fireEvent.click(fileButton)

      await waitFor(() => expect(received).toHaveLength(2))
      expect(getTurnDiffMock).toHaveBeenCalledTimes(1)
      expect(received[1]).toEqual({
        title: 'Review · 1 file changed',
        patch,
        truncated: false,
        focusPath: 'src/chat/AgentModelPicker.tsx',
        conversationId: 'conv_1',
      })
    } finally {
      unsubscribe()
    }
  })

  it('ignores late turn diff responses after switching conversations', async () => {
    let resolvePatch!: (value: string) => void
    getTurnDiffMock.mockReturnValue(
      new Promise<string>((resolve) => {
        resolvePatch = resolve
      }),
    )

    const received: DockDiffPayload[] = []
    const unsubscribe = onDockDiffPreviewRequest((payload) => received.push(payload))

    try {
      const message = buildAssistantMessage({ id: 'msg-late-1', turn_diff: sampleSummary })
      const { rerender } = render(
        <LangContext.Provider value="en">
          <MessageBubble message={message} conversationId="conv_a" />
        </LangContext.Provider>,
      )

      fireEvent.click(screen.getByRole('button', { name: 'Review' }))
      rerender(
        <LangContext.Provider value="en">
          <MessageBubble message={message} conversationId="conv_b" />
        </LangContext.Provider>,
      )

      resolvePatch('diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-1\n+2')
      await new Promise((resolve) => setTimeout(resolve, 20))
      expect(received).toHaveLength(0)
    } finally {
      unsubscribe()
    }
  })
})

describe('DiffView focusPath', () => {
  it('auto-expands the focused file even when more than 3 files are in the patch', () => {
    const patch = ['a.ts', 'b.ts', 'c.ts', 'd.ts']
      .map(
        (name, idx) =>
          `diff --git a/${name} b/${name}\n--- a/${name}\n+++ b/${name}\n@@ -1,1 +1,1 @@\n-old_${idx}_zzz\n+ADDED_LINE_${idx}_qqq`,
      )
      .join('\n')

    render(<DiffView patch={patch} focusPath="d.ts" focusNonce={1} lang="en" />)
    expect(screen.queryByText('ADDED_LINE_0_qqq')).not.toBeInTheDocument()
    expect(screen.getByText('ADDED_LINE_3_qqq')).toBeInTheDocument()
  })
})
