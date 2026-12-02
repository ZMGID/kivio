import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { LangContext } from '../components/i18n'
import { MessageBubble } from './MessageBubble'
import { DiffReviewPane, DiffView } from './dock/DiffView'
import { onDockDiffPreviewRequest, type DockDiffPayload } from './dock/dockPreview'
import {
  buildTurnChangesTree,
  clearTurnPatchCache,
  isNonMutatingShellCommand,
  loadTurnChangesPatch,
  resolveTurnChanges,
} from './turnChanges'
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

describe('resolveTurnChanges & conversation attribution', () => {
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

  it('suppresses false-positive turn_diff when a turn only ran read/search/test tools or was interrupted without mutating tools', () => {
    const pollutedSummary = {
      totalFiles: 4,
      additions: 465,
      deletions: 58,
      files: [
        { path: 'src/otherConv1.ts', status: 'M', additions: 400, deletions: 50, binary: false },
        { path: 'src/otherConv2.ts', status: 'M', additions: 65, deletions: 8, binary: false },
      ],
      truncated: false,
      diffId: 'turndiff-11111111-1111-4111-8111-111111111111',
    }

    // Interrupted research turn with read/grep/shell inspection only
    const researchTurn = buildAssistantMessage({
      stream_outcome: 'cancelled',
      turn_diff: pollutedSummary,
      tool_calls: [
        { id: 't1', name: 'read_file', status: 'completed', arguments: { Path: 'C:/Work/Kivio/CONTEXT.md' } },
        { id: 't2', name: 'run_command', status: 'completed', arguments: { CommandLine: 'git grep -n "title" src/' } },
      ],
    })
    expect(resolveTurnChanges(researchTurn)).toBeNull()

    // Interrupted turn before any tool executed
    const emptyCancelledTurn = buildAssistantMessage({
      run_entry: 'send',
      stream_outcome: 'cancelled',
      turn_diff: pollutedSummary,
      tool_calls: [],
    })
    expect(resolveTurnChanges(emptyCancelledTurn)).toBeNull()
  })

  it('narrows polluted turn_diff & patch to only this turns edited files when verification shell commands also ran', async () => {
    const combinedPatch = [
      'diff --git a/src/chat/InputBar.tsx b/src/chat/InputBar.tsx',
      '--- a/src/chat/InputBar.tsx',
      '+++ b/src/chat/InputBar.tsx',
      '@@ -10,2 +10,2 @@',
      '-oldBanner',
      '+newCleanInput',
      'diff --git a/src/other/Unrelated.tsx b/src/other/Unrelated.tsx',
      '--- a/src/other/Unrelated.tsx',
      '+++ b/src/other/Unrelated.tsx',
      '@@ -1,1 +1,3 @@',
      '-x',
      '+y',
      '+z',
    ].join('\n')
    getTurnDiffMock.mockResolvedValue(combinedPatch)

    const message = buildAssistantMessage({
      turn_diff: {
        totalFiles: 12,
        additions: 102,
        deletions: 37,
        files: [
          { path: 'src/chat/InputBar.tsx', status: 'M', additions: 5, deletions: 30, binary: false },
          { path: 'src/other/Unrelated.tsx', status: 'M', additions: 97, deletions: 7, binary: false },
        ],
        truncated: false,
        diffId: 'turndiff-22222222-2222-4222-8222-222222222222',
      },
      tool_calls: [
        {
          id: 'tc-edit',
          name: 'Edit',
          status: 'completed',
          arguments: { file_path: 'C:\\Work\\Kivio\\src\\chat\\InputBar.tsx', old_string: 'a', new_string: 'b' },
        },
        {
          id: 'tc-test',
          name: 'Bash',
          status: 'completed',
          arguments: { command: 'npx vitest run src/chat/InputBar.test.tsx && tsc --noEmit 2>&1' },
        },
      ],
    })

    const view = resolveTurnChanges(message)
    expect(view).not.toBeNull()
    expect(view!.totalFiles).toBe(1)
    expect(view!.additions).toBe(5)
    expect(view!.deletions).toBe(30)
    expect(view!.files.map((f) => f.path)).toEqual(['src/chat/InputBar.tsx'])

    const filteredPatch = await loadTurnChangesPatch('conv_1', view!)
    expect(filteredPatch).toContain('src/chat/InputBar.tsx')
    expect(filteredPatch).not.toContain('src/other/Unrelated.tsx')
  })

  it('classifies inspection/test shell commands vs mutating shell commands conservatively', () => {
    expect(isNonMutatingShellCommand('git status --short && vitest run 2>&1')).toBe(true)
    expect(isNonMutatingShellCommand('npm run typecheck && npm run lint')).toBe(true)
    expect(isNonMutatingShellCommand('cargo test --lib turn_diff')).toBe(true)
    expect(isNonMutatingShellCommand('npm run protocol:generate')).toBe(false)
    expect(isNonMutatingShellCommand('eslint --fix src/')).toBe(false)
    expect(isNonMutatingShellCommand('echo hi > out.txt')).toBe(false)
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

  it('builds a compacted directory tree with aggregated stats', () => {
    const tree = buildTurnChangesTree([
      { path: 'src/chat/dock/DiffView.tsx', basename: 'DiffView.tsx', directory: 'src/chat/dock', status: 'M', additions: 12, deletions: 4, binary: false },
      { path: 'src/chat/dock/RightDock.tsx', basename: 'RightDock.tsx', directory: 'src/chat/dock', status: 'M', additions: 3, deletions: 1, binary: false },
      { path: 'README.md', basename: 'README.md', directory: '', status: 'M', additions: 2, deletions: 0, binary: false },
    ])
    expect(tree).toHaveLength(2)
    expect(tree[0]).toMatchObject({
      kind: 'directory',
      name: 'src/chat/dock',
      path: 'src/chat/dock',
      additions: 15,
      deletions: 5,
    })
    expect(tree[1]).toMatchObject({
      kind: 'file',
      name: 'README.md',
    })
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

  it('hides the card while streaming and renders compacted directory tree after settling', () => {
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
    expect(screen.getByText('src/chat')).toBeInTheDocument()
    expect(screen.getByText('AgentModelPicker.tsx')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Review' })).toBeInTheDocument()
  })

  it('toggles folder expansion and opens RightDock diff review for full turn or focused file', async () => {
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
        focusPath: 'src/chat/AgentModelPicker.tsx',
        conversationId: 'conv_1',
        turnMessageId: 'msg-expand-1',
      })

      // Click file row -> uses cached patch and focuses clicked file
      const fileButton = screen.getByRole('button', { name: /AgentModelPicker\.tsx/i })
      fireEvent.click(fileButton)

      await waitFor(() => expect(received).toHaveLength(2))
      expect(getTurnDiffMock).toHaveBeenCalledTimes(1)
      expect(received[1]).toEqual({
        title: 'Review · 1 file changed',
        patch,
        truncated: false,
        focusPath: 'src/chat/AgentModelPicker.tsx',
        conversationId: 'conv_1',
        turnMessageId: 'msg-expand-1',
      })

      // Collapse all folders hides nested file row; expanding restores it
      fireEvent.click(screen.getByRole('button', { name: 'Collapse all folders' }))
      expect(screen.queryByRole('button', { name: /AgentModelPicker\.tsx/i })).not.toBeInTheDocument()
      fireEvent.click(screen.getByRole('button', { name: 'Expand all folders' }))
      expect(screen.getByRole('button', { name: /AgentModelPicker\.tsx/i })).toBeInTheDocument()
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

describe('DiffView & DiffReviewPane', () => {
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

  it('switches between conversation turns and toggles split diff view in DiffReviewPane', async () => {
    const turn1Patch = 'diff --git a/one.ts b/one.ts\n--- a/one.ts\n+++ b/one.ts\n@@ -1,1 +1,1 @@\n-old_one\n+NEW_TURN_ONE'
    const turn2Patch = 'diff --git a/two.ts b/two.ts\n--- a/two.ts\n+++ b/two.ts\n@@ -1,1 +1,1 @@\n-old_two\n+NEW_TURN_TWO'
    getTurnDiffMock.mockImplementation(async (_conv, diffId) =>
      diffId.startsWith('turndiff-00000001') ? turn1Patch : turn2Patch,
    )

    const messages: ChatMessage[] = [
      buildAssistantMessage({
        id: 'm1',
        turn_diff: {
          totalFiles: 1,
          additions: 1,
          deletions: 1,
          files: [{ path: 'one.ts', status: 'M', additions: 1, deletions: 1, binary: false }],
          truncated: false,
          diffId: 'turndiff-00000001-1111-4111-8111-111111111111',
        },
      }),
      buildAssistantMessage({
        id: 'm2',
        turn_diff: {
          totalFiles: 1,
          additions: 1,
          deletions: 1,
          files: [{ path: 'two.ts', status: 'M', additions: 1, deletions: 1, binary: false }],
          truncated: false,
          diffId: 'turndiff-00000002-2222-4222-8222-222222222222',
        },
      }),
    ]

    render(
      <DiffReviewPane
        title="Review"
        patch={turn2Patch}
        turnMessageId="m2"
        conversationId="conv_1"
        conversationMessages={messages}
        lang="en"
        onClose={() => {}}
      />,
    )

    expect(screen.getByText('Latest turn')).toBeInTheDocument()
    expect(screen.getByText('NEW_TURN_TWO')).toBeInTheDocument()

    // Switch to Split diff view
    fireEvent.click(screen.getByRole('button', { name: 'Split diff view' }))
    expect(screen.getByRole('button', { name: 'Unified diff view' })).toBeInTheDocument()
    expect(screen.getByText('NEW_TURN_TWO')).toBeInTheDocument()

    // Switch to Turn 1 via dropdown
    fireEvent.click(screen.getByRole('button', { name: /Latest turn/i }))
    fireEvent.click(screen.getByRole('button', { name: /^Turn 1\b/i }))
    await waitFor(() => expect(screen.getByText('NEW_TURN_ONE')).toBeInTheDocument())
  })
})
