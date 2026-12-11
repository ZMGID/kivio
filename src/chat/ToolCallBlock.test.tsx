import { fireEvent, render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { beforeEach, describe, expect, it, vi } from 'vitest'

beforeEach(() => {
  HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
  HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
})

const openExternal = vi.fn(() => Promise.resolve())
vi.mock('../api/tauri', () => ({
  api: {
    get openExternal() {
      return openExternal
    },
    get openLocalFile() {
      return vi.fn(() => Promise.resolve())
    },
    onAutomationRun: () => Promise.resolve(() => {}),
  },
  isTauriRuntime: () => true,
}))

const PNG = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUg'
vi.mock('./attachmentPreview', () => ({
  loadAttachmentDataUrl: () => Promise.resolve(PNG),
  openAttachment: () => Promise.resolve(),
}))

import { ImageReadCluster, ToolCallBlock, ToolCallCluster } from './ToolCallBlock'
import type { ChatMessageSegment, ToolCallRecord } from './types'
import { i18n, LangContext } from '../components/i18n'
import { ReasoningPreviewContext } from './reasoningPreview'
import { mergeSubagentProgress } from './streamApply'
import { onDockDiffPreviewRequest, onDockPreviewRequest } from './dock/dockPreview'

function buildToolCall(overrides: Partial<ToolCallRecord> = {}): ToolCallRecord {
  return {
    id: 'tool-1',
    toolName: 'read_file',
    status: 'success',
    result_preview: 'file contents loaded',
    ...overrides,
  }
}

function toolSegments(...ids: string[]): ChatMessageSegment[] {
  return ids.map((id, order) => ({ id: `segment-${id}`, kind: 'tool', phase: 'tool_loop', order, tool_call_id: id }))
}

function toolIndex(...calls: ToolCallRecord[]): ReadonlyMap<string, ToolCallRecord> {
  return new Map(calls.map(call => [call.id, call]))
}

it('shows the Kivio mid-turn message as Markdown', () => {
  render(<ToolCallBlock toolCall={buildToolCall({ serverId: 'Kivio-server', toolName: 'send_to_user',
    structuredContent: { kivioMessage: '**Draft before confirmation**' } })} />)
  expect(screen.getByText('Draft before confirmation')).toBeVisible()
  expect(screen.queryByText('**Draft before confirmation**')).toBeNull()
})

it.each([
  ['tool_search', { query: 'project catalog' }, 'Find Kivio tools', 'project catalog'],
  ['kivio_thread_queue', { action: 'reorder' }, 'Reorder queued messages', ''],
  ['kivio_project_clone', { url: 'https://example.com/repo' }, 'Clone project', 'https://example.com/repo'],
  ['kivio_workflow_stop', {}, 'Stop workflow', ''],
  ['pull_request_review', { url: 'https://example.com/pull/1' }, 'Review pull request', 'https://example.com/pull/1'],
  ['device_screenshot', {}, 'Screenshot device', ''],
  ['orchestrator_capabilities', { search: 'codex' }, 'List available agents', 'codex'],
  ['delegate_task', { agent: 'codex', task: 'Audit auth flow' }, 'Delegate task', 'codex · Audit auth flow'],
  ['create_threads', { threads: [{ agent: 'codex', title: 'One' }, { agent: 'claude', title: 'Two' }] }, 'Create threads', '2 threads'],
  ['task_status', { task_id: 'job-1' }, 'Check task status', 'job-1'],
  ['kivio_thread_send', { thread_id: 'conv-1', text: 'Continue with tests' }, 'Send thread', 'Continue with tests'],
  ['kivio_thread_wait', { thread_ids: ['conv-1', 'conv-2'] }, 'Wait thread', '2 threads'],
])('shows a readable work record for the Kivio tool %s', (name, args, label, target) => {
  render(<ToolCallBlock toolCall={buildToolCall({
    toolName: 'mcp__Kivio-server__tool_call', source: 'external_cli',
    arguments: JSON.stringify({ name, arguments: args }),
    result_preview: JSON.stringify({ content: [{ type: 'text', text: 'Result details' }] }),
  })} />)
  const disclosure = screen.getByRole('button', { name: [label, target].filter(Boolean).join(' ') })
  expect(disclosure).toBeVisible()
  fireEvent.click(disclosure)
  expect(screen.getByText('Result details')).toBeVisible()
})

it('renders on-demand tool:// discovery reads as tool search instead of folder or file reads', () => {
  const { container, unmount } = render(
    <ToolCallBlock toolCall={buildToolCall({ toolName: 'read', source: 'native', arguments: { path: 'tool://' } })} />,
  )
  expect(screen.getByRole('button', { name: 'Find Kivio tools' })).toBeVisible()
  expect(container.querySelector('svg[data-tool-icon="search"]')).toBeVisible()
  expect(container.querySelector('svg[data-tool-icon="folder"]')).toBeNull()
  unmount()

  const detail = render(
    <ToolCallBlock toolCall={buildToolCall({ toolName: 'read', source: 'native', arguments: { path: 'tool://delegate_task' } })} />,
  )
  expect(screen.getByRole('button', { name: 'Inspect Kivio tool delegate_task' })).toBeVisible()
  expect(screen.queryByRole('button', { name: /打开文件/ })).toBeNull()
  expect(detail.container.querySelector('svg[data-tool-icon="search"]')).toBeVisible()
})

describe('file tool icons', () => {
  it.each([
    ['read_file', 'main.py', 'read'],
    ['write_file', 'main.rs', 'write'],
    ['edit_file', 'App.tsx', 'edit'],
  ])('uses the unified linear action icon for %s', (toolName, path, icon) => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName, arguments: { path } })} />)
    expect(container.querySelector(`svg[data-tool-icon="${icon}"]`)).toBeVisible()
    expect(container.querySelector('use')).toBeNull()
  })
  it('uses the folder icon when native read returns a directory listing', () => {
    const { container } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'read',
          source: 'native',
          arguments: { path: '/Users/zmair/Desktop' },
          result_preview: '{ "entries": [ { "path": "/Users/zmair/Desktop/docs" } ], "path": "/Users/zmair/Desktop" }',
        })}
      />,
    )
    expect(container.querySelector('svg[data-tool-icon="folder"]')).toBeVisible()
  })
  it('preserves the failure indicator for file operations', () => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ status: 'error', arguments: { path: 'main.py' } })} />)
    expect(container.querySelector('.lucide-circle-alert')).not.toBeNull()
    expect(container.querySelector('svg[data-tool-icon="read"]')).toBeNull()
  })
})

it.each([
  { name: 'Grep', kind: 'read', rawInput: { pattern: 'TODO' }, label: 'Grep', target: 'TODO', icon: 'search' },
  { name: 'glob', kind: 'search', rawInput: { pattern: '**/*.ts' }, label: 'Glob', target: '**/*.ts', icon: 'glob' },
  { name: 'Write', kind: 'edit', rawInput: { file_path: 'notes.txt' }, label: 'Write', target: 'notes.txt', icon: 'write' },
  { name: 'Write `notes.txt`', kind: 'edit', rawInput: { variant: 'Write', file_path: 'notes.txt' }, label: 'Write', target: 'notes.txt', icon: 'write' },
  { name: 'write_file: notes.txt', kind: 'edit', rawInput: { path: 'notes.txt' }, label: 'Write', target: 'notes.txt', icon: 'write' },
  { name: 'git status', kind: 'execute', label: 'Run', target: 'git status', icon: 'terminal' },
  { name: 'delegate_task: Check the build', kind: 'execute', rawInput: { goal: 'Check the build' }, label: 'delegate_task: Check the build', icon: 'tool' },
  { name: 'Read', rawInput: { file_path: 'notes.txt' }, label: 'Read', target: 'notes.txt', icon: 'read' },
  { name: 'Edit', rawInput: { file_path: 'notes.txt' }, label: 'Edit', target: 'notes.txt', icon: 'edit' },
  { name: 'image_view', rawInput: { path: 'preview.png' }, label: 'View image', target: 'preview.png', icon: 'lens' },
])('shows the reported local CLI action $name', ({ name, kind, rawInput, label, target, icon }) => {
  const frame = kind ? { sessionUpdate: 'tool_call', kind, title: name, rawInput } : undefined
  const { container } = render(<ToolCallBlock toolCall={buildToolCall({
    toolName: name,
    source: 'external_cli',
    arguments: frame ?? rawInput,
    structuredContent: frame,
  })} />)
  expect(screen.getByText(label, { exact: true })).toBeVisible()
  if (target) expect(screen.getByText(target, { exact: true })).toBeVisible()
  expect(container.querySelector(`svg[data-tool-icon="${icon}"]`)).toBeVisible()
  expect(container).not.toHaveTextContent('sessionUpdate')
})

describe('tool-specific icons', () => {
  it.each([
    ['knowledge_search', 'native', {}, 'svg:has([data-nav-motion="knowledge"])'],
    ['mcp__Kivio-server__kivio_knowledge_search', 'external_cli', {}, 'svg:has([data-nav-motion="knowledge"])'],
    ['mcp__Kivio-server__tool_call', 'external_cli', { name: 'kivio_knowledge_search', arguments: {} }, 'svg:has([data-nav-motion="knowledge"])'],
    ['advisor', 'native', {}, 'svg[data-tool-icon="advisor"]'],
  ] as const)('shows the action icon for %s', (toolName, source, args, icon) => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName, source, arguments: args })} />)
    expect(container.querySelector(icon)).toBeInTheDocument()
  })
})

describe('HTML tool labels', () => {
  it.each([
    ['html_render', 'Render HTML'],
    ['mcp__kivio__html_render', 'Render HTML'],
    ['mcp__Kivio-server__html_render', 'Render HTML'],
    ['Kivio-server.html_render', 'Render HTML'],
    ['Kivio-server/html_render', 'Render HTML'],
    ['Kivio-server__html_render', 'Render HTML'],
    ['html_preview', 'Preview HTML'],
    ['mcp__kivio__html_preview', 'Preview HTML'],
    ['mcp__Kivio-server__html_preview', 'Preview HTML'],
    ['Kivio-server.html_preview', 'Preview HTML'],
    ['Kivio-server/html_preview', 'Preview HTML'],
    ['Kivio-server__html_preview', 'Preview HTML'],
  ])('shows a friendly name for %s', (name, label) => {
    render(<ToolCallBlock toolCall={buildToolCall({ name, toolName: name, status: 'completed' })} />)
    expect(screen.getByText(label)).toBeInTheDocument()
  })
})

describe('Kivio-server tool labels', () => {
  it.each([
    [{ read_id: 'paper' }, 'Read Kivio theme'],
    [{ appearance: 'dark' }, 'Update Kivio theme'],
    [{ color: 'paper' }, 'Update Kivio theme'],
    [{ publish: { name: 'Paper' } }, 'Publish Kivio theme'],
  ])('uses the appropriate theme action for %j', (args, label) => {
    render(<ToolCallBlock toolCall={buildToolCall({ toolName: 'mcp__Kivio-server__kivio_theme', arguments: args })} />)
    expect(screen.getByText(label)).toBeInTheDocument()
  })

  it('shows the number for a failed PR operation through tool_call', () => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName: 'mcp__Kivio-server__tool_call', arguments: { name: 'link_pull_request', arguments: { number: 26 } },
      status: 'error',
    })} />)
    expect(screen.getByRole('button', { name: 'Link PR #26' })).toBeInTheDocument()
  })
})

describe('Kivio-server tool icons', () => {
  it.each([
    'mcp__Kivio-server__html_render', 'Kivio-server.html_preview',
    'Kivio-server/html_render', 'Kivio-server__html_preview', 'mcp__kivio__html_render',
  ])('uses the Kivio logo for %s', name => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ name, toolName: name, source: 'external_cli' })} />)
    expect(container.querySelector('img')).toHaveAttribute('src', '/kivio-server.png')
  })

  it.each([
    { server_name: 'Kivio-server' },
    { serverName: 'Kivio-server' },
    { structured_content: { sessionUpdate: 'tool_call', name: 'Kivio-server/html_render' } },
    { structuredContent: { sessionUpdate: 'tool_call_update', toolName: 'kivio/html_preview' } },
    { structured_content: { sessionUpdate: 'tool_call_update', rawOutput: { metadata: {
      toolCalls: [{ tool: 'Kivio-server.html_render', status: 'running' }],
    } } } },
  ] satisfies Partial<ToolCallRecord>[])('recognizes server identity from record metadata: %j', metadata => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName: 'execute', source: 'external_cli', ...metadata })} />)
    expect(container.querySelector('img')).toHaveAttribute('src', '/kivio-server.png')
  })

  it.each(['pending', 'running', 'completed'] as const)('uses the logo in the cluster while %s', status => {
    const call = buildToolCall({ toolName: 'mcp__Kivio-server__html_preview', status })
    const { container } = render(<ToolCallCluster segments={toolSegments(call.id)} toolCalls={[call]} toolCallById={toolIndex(call)} messageStreaming={status !== 'completed'}>{() => null}</ToolCallCluster>)
    expect(container.querySelector('img')).toHaveAttribute('src', '/kivio-server.png')
  })

  it.each(['error', 'cancelled', 'skipped'] as const)('preserves the %s status icon', status => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName: 'Kivio-server.html_render', status })} />)
    expect(container.querySelector('img')).toBeNull()
    expect(container.querySelector('.lucide-circle-alert, .lucide-circle-x, .lucide-circle-slash')).not.toBeNull()
  })

  it.each(['html_render', 'mcp__other__html_render', 'other-Kivio-server.html_render', 'Kivio-serverless.html_preview', 'execute'])('keeps the generic icon for %s', toolName => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName, source: 'external_cli' })} />)
    expect(container.querySelector('img')).toBeNull()
  })

  it.each([
    { toolCalls: [] }, { toolCalls: [null] }, { toolCalls: [{ tool: 'other.html_render' }] },
    { toolCalls: [{ tool: 'Kivio-server.html_render' }, { tool: 'other.html_preview' }] },
  ])('keeps the generic icon for unknown or mixed nested calls: %j', ({ toolCalls }) => {
    const { container } = render(<ToolCallBlock toolCall={buildToolCall({ toolName: 'execute', source: 'external_cli',
      structured_content: { sessionUpdate: 'tool_call_update', rawOutput: { metadata: { toolCalls } } },
    })} />)
    expect(container.querySelector('img')).toBeNull()
  })
})

describe('ToolCallCluster', () => {
  it('prefers an older active tool over a later completed one', () => {
    const toolCalls = [
      buildToolCall({ id: 'a', status: 'running', arguments: { path: '/tmp/active.ts' } }),
      buildToolCall({ id: 'b', toolName: 'run_command', status: 'success', arguments: { command: 'echo done' } }),
    ]
    render(<ToolCallCluster segments={toolSegments('a', 'b')} toolCalls={toolCalls} toolCallById={toolIndex(...toolCalls)} messageStreaming>{() => null}</ToolCallCluster>)
    const row = screen.getByRole('button')
    expect(row).toHaveTextContent('active.ts')
    expect(row).not.toHaveTextContent('echo done')
  })

  it('uses a semantic summary when completed and displays outcome counts once', () => {
    const toolCalls = [
      buildToolCall({ id: 'a', status: 'error', arguments: { path: 'a.ts' } }),
      buildToolCall({ id: 'b', status: 'cancelled', arguments: { path: 'b.ts' } }),
    ]
    render(<ToolCallCluster segments={toolSegments('a', 'b')} toolCalls={toolCalls} toolCallById={toolIndex(...toolCalls)} messageStreaming={false}>{() => null}</ToolCallCluster>)
    const row = screen.getByRole('button')
    expect(row).toHaveTextContent('Read 2 files')
    expect(row).not.toHaveTextContent('Failed')
    expect(row.textContent?.match(/1 stopped/g)).toHaveLength(1)
  })

  it('summarizes indexed records for this cluster without including unrelated calls', () => {
    const first = buildToolCall({ id: 'a', arguments: { path: 'a.ts' } })
    const stale = buildToolCall({ id: 'b', arguments: { path: 'b.ts' } })
    const latest: ToolCallRecord = { ...stale, status: 'error' }
    const unrelated = buildToolCall({ id: 'outside', status: 'cancelled' })
    render(<ToolCallCluster segments={toolSegments('a', 'b')} toolCalls={[first, stale]} toolCallById={toolIndex(first, latest, unrelated)} messageStreaming={false}>{() => null}</ToolCallCluster>)
    const row = screen.getByRole('button')
    expect(row).toHaveTextContent('Read 2 files')
    expect(row).not.toHaveTextContent('Failed')
    expect(row).not.toHaveTextContent('已停止')
  })

  it('mounts children lazily and stays open on append and completion without moving scroll', async () => {
    const onExpand = vi.fn()
    const children = vi.fn(() => <div>Details</div>)
    const first = buildToolCall({ id: 'a', status: 'running' })
    const second = buildToolCall({ id: 'b' })
    const completed: ToolCallRecord = { ...first, status: 'success' }
    const { rerender, container } = render(
      <ToolCallCluster segments={toolSegments('a')} toolCalls={[first]} toolCallById={toolIndex(first)} messageStreaming onExpand={onExpand}>{children}</ToolCallCluster>,
    )
    expect(children).not.toHaveBeenCalled()
    await userEvent.click(screen.getByRole('button'))
    expect(onExpand).toHaveBeenCalledOnce()
    expect(screen.getByText('Details')).toBeVisible()
    const scroll = container.querySelector<HTMLElement>('.custom-scrollbar')!
    scroll.scrollTop = 42
    rerender(<ToolCallCluster segments={toolSegments('a', 'b')} toolCalls={[first, second]} toolCallById={toolIndex(first, second)} messageStreaming onExpand={onExpand}>{children}</ToolCallCluster>)
    rerender(<ToolCallCluster segments={toolSegments('a', 'b')} toolCalls={[completed, second]} toolCallById={toolIndex(completed, second)} messageStreaming={false} onExpand={onExpand}>{children}</ToolCallCluster>)
    expect(screen.getByRole('button')).toHaveAttribute('aria-expanded', 'true')
    expect(container.querySelector('.custom-scrollbar')).toBe(scroll)
    expect(scroll.scrollTop).toBe(42)
    expect(onExpand).toHaveBeenCalledOnce()
  })

  it('respects reasoning preview privacy and uses incumbent thinking labels', () => {
    const segment: ChatMessageSegment = { id: 'r', kind: 'reasoning', phase: 'tool_loop', order: 0 }
    const { rerender } = render(
      <ReasoningPreviewContext.Provider value={false}>
        <ToolCallCluster segments={[segment]} toolCalls={[]} toolCallById={toolIndex()} messageStreaming latestReasoning={{ text: 'private thought', streaming: true }}>{() => null}</ToolCallCluster>
      </ReasoningPreviewContext.Provider>,
    )
    expect(screen.getByRole('button')).toHaveTextContent('Thinking…')
    expect(screen.getByRole('button')).toHaveAttribute('title', '展开完整思考')
    expect(screen.queryByText('private thought')).not.toBeInTheDocument()
    rerender(<ToolCallCluster segments={[segment]} toolCalls={[]} toolCallById={toolIndex()} messageStreaming={false}>{() => null}</ToolCallCluster>)
    expect(screen.getByRole('button')).toHaveTextContent('Thought')
  })
})

describe('ToolCallBlock', () => {
  it('opens the current result without serializing payloads while the tool is collapsed', async () => {
    const user = userEvent.setup()
    const old = vi.fn(() => ({ answer: 'stale' }))
    const current = vi.fn(() => ({ answer: 'latest result' }))
    const call = buildToolCall({ toolName: 'run_command', result_preview: '', result: { toJSON: old } })
    const { rerender } = render(<ToolCallBlock toolCall={call} />)
    rerender(<ToolCallBlock toolCall={{ ...call, result: { toJSON: current } }} />)
    const button = screen.getByRole('button')
    expect(button).toHaveAttribute('aria-expanded', 'false')
    expect(old).not.toHaveBeenCalled()
    expect(current).not.toHaveBeenCalled()
    await user.click(button)
    expect(screen.getByText(/latest result/)).toBeVisible()
    expect(old).not.toHaveBeenCalled()
  })

  it('opens a historical edit patch with the keyboard or by clicking the diff counts', async () => {
    const user = userEvent.setup()
    const preview = vi.fn()
    const unsubscribe = onDockDiffPreviewRequest(preview)
    try {
      render(<ToolCallBlock toolCall={buildToolCall({
        toolName: 'Edit', source: 'external_cli', arguments: {
          file_path: 'src/main.ts', old_string: 'before', new_string: 'after',
        },
      })} />)
      const button = screen.getByRole('button', { name: /^Edit\b/ })
      await user.tab()
      expect(button).toHaveFocus()
      await user.tab()
      expect(screen.getByRole('button', { name: /main\.ts/ })).toHaveFocus()
      await user.keyboard('{Enter}')
      await user.click(screen.getByText('+1', { exact: true }))
      const patch = { title: 'Edit main.ts', patch: '--- a/src/main.ts\n+++ b/src/main.ts\n@@ @@\n- before\n+ after' }
      expect(preview.mock.calls).toEqual([[patch], [patch]])
      expect(button).toHaveAttribute('aria-expanded', 'false')
      await user.click(button)
      expect(screen.getByText('- before')).toBeVisible()
      expect(screen.getByText('+ after')).toBeVisible()
    } finally {
      unsubscribe()
    }
  })

  it('streams multiline external tool output at the bottom and keeps terminal rendering unchanged', () => {
    const first = `${'x'.repeat(230)}\nsecond line`
    const call = buildToolCall({
      toolName: 'run_command', source: 'external_cli', status: 'running',
      arguments: { command: 'npm test' }, result_preview: first,
    })
    const { container, rerender } = render(<ToolCallBlock toolCall={call} defaultOpen />)
    const output = container.querySelector<HTMLPreElement>('pre.custom-scrollbar')
    expect(output).not.toBeNull()
    expect(output?.textContent).toBe(first)
    Object.defineProperty(output!, 'scrollHeight', { configurable: true, value: 900 })
    output!.scrollTop = 0
    rerender(<ToolCallBlock toolCall={{ ...call, result_preview: `${first}\nthird line` }} defaultOpen />)
    expect(output?.textContent).toBe(`${first}\nthird line`)
    expect(output?.scrollTop).toBe(900)
    rerender(<ToolCallBlock toolCall={{ ...call, status: 'success', result_preview: 'finished\nok' }} defaultOpen />)
    expect(screen.getByText('finished ok')).toBeVisible()
    expect(container.querySelector('pre.custom-scrollbar')).toBeNull()
  })

  it('updates progress on the collapsed MCP card and clears it when the call finishes', () => {
    const call = buildToolCall({
      toolName: 'mcp__docs__index', source: 'mcp', status: 'running', result_preview: '1/3 · scanning',
    })
    const { rerender } = render(<ToolCallBlock toolCall={call} />)
    expect(screen.getByRole('button', { name: /1\/3 · scanning/ })).toHaveAttribute('aria-expanded', 'false')
    rerender(<ToolCallBlock toolCall={{ ...call, result_preview: '2/3 · indexing' }} />)
    expect(screen.getByRole('button', { name: /2\/3 · indexing/ })).toBeVisible()
    rerender(<ToolCallBlock toolCall={{ ...call, status: 'success', result_preview: 'complete' }} />)
    expect(screen.queryByText('2/3 · indexing')).not.toBeInTheDocument()
  })

  it('keeps a running tool collapsed by default until its disclosure is opened', async () => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName: 'run_command', source: 'external_cli', status: 'running', result_preview: 'live output',
    })} />)
    expect(screen.queryByText('live output')).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: /Run/ }))
    expect(screen.getByText('live output')).toBeVisible()
  })

  it.each([
    ['Agent', /Running/],
    ['web_search', /Web search/],
  ] as const)('shows external %s partial output inside its disclosure', async (toolName, label) => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName, source: 'external_cli', status: 'running', result_preview: 'partial\noutput',
    })} />)
    await userEvent.click(screen.getByRole('button', { name: label }))
    expect(within(screen.queryByRole('dialog') ?? document.body).getByText(/partial/).textContent).toBe('partial\noutput')
  })

  it.each([
    ['skill', { name: 'pdf', arguments: 'extract tables' }],
    ['skill_activate', { name: 'pdf', arguments: 'extract tables' }],
    ['Skill', { skill: 'pdf', args: 'extract tables' }],
  ])('shows the skill name for %s while retaining arguments in details', async (toolName, args) => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName, arguments: args, argument_preview: JSON.stringify(args),
    })} />)
    const header = screen.getByRole('button', { name: 'Activate skill pdf' })
    expect(within(header).queryByText(/extract tables/)).not.toBeInTheDocument()
    await userEvent.click(header)
    expect(screen.getByText(/extract tables/)).toBeInTheDocument()
  })

  it.each(['pending', 'running'] as const)('does not claim a %s image read is already viewed', status => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName: 'read', status, arguments: { path: '/tmp/one.png' },
    })} />)
    expect(screen.queryByText(/Viewed/)).not.toBeInTheDocument()
  })

  it.each(['error', 'cancelled', 'skipped'] as const)('does not claim a %s image read succeeded', async status => {
    render(<ToolCallBlock toolCall={buildToolCall({
      toolName: 'read', status, arguments: { path: '/tmp/missing.png' },
      error: 'Image file was not read',
    })} />)
    expect(screen.queryByText(/Viewed/)).not.toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: /Read/ }))
    expect(screen.getByText('Image file was not read')).toBeVisible()
  })

  it('counts one image when the same path was read three times', async () => {
    render(<ImageReadCluster toolCalls={Array.from({ length: 3 }, (_, index) => buildToolCall({
      id: `read-${index}`, toolName: 'read',
      arguments: { path: '/tmp/board.png' },
      structured_content: { type: 'image_read', count: 1 },
      artifacts: [{ id: `art_${index}`, name: 'board.png', path: '/tmp/board.png', mime_type: 'image/png', data_url: PNG }],
    }))} />)
    const header = screen.getByRole('button', { name: /Viewed 1 image/ })
    await userEvent.click(header)
    expect(screen.getAllByRole('button', { name: '预览图片' })).toHaveLength(1)
  })

  it('keeps distinct images with the same filename when only artifact IDs are available', async () => {
    render(<ImageReadCluster toolCalls={['art_a', 'art_b', 'art_a'].map(id => buildToolCall({
      id: `read-${id}`, toolName: 'read',
      artifacts: [{ id, name: 'image.png', mime_type: 'image/png', data_url: PNG }],
    }))} />)
    await userEvent.click(screen.getByRole('button', { name: /Viewed 2 images/ }))
    expect(screen.getAllByRole('button', { name: '预览图片' })).toHaveLength(2)
  })

  it('retains counts for older image reads without thumbnail identities', () => {
    render(<ImageReadCluster toolCalls={[
      buildToolCall({ id: 'old', toolName: 'read', structured_content: { type: 'image_read', count: 2 } }),
      buildToolCall({ id: 'new', toolName: 'read', arguments: { path: '/tmp/one.png' } }),
    ]} />)
    expect(screen.getByRole('button', { name: /Viewed 3 images/ })).toBeInTheDocument()
  })

  it('shows the basename and opens a file preview using the keyboard or filename', async () => {
    const user = userEvent.setup()
    const preview = vi.fn(() => true)
    const unsubscribe = onDockPreviewRequest(preview)
    try {
      render(<ToolCallBlock toolCall={buildToolCall({ arguments: { path: 'src/a/README.md' } })} />)
      const disclosure = screen.getByRole('button', { name: /^Read\b/ })
      const file = screen.getByRole('button', { name: /README\.md/ })
      expect(file).toHaveTextContent(/^README\.md$/)
      await user.tab()
      expect(disclosure).toHaveFocus()
      await user.tab()
      expect(file).toHaveFocus()
      await user.keyboard(' ')
      await user.click(file)
      expect(preview.mock.calls).toEqual([['src/a/README.md', undefined], ['src/a/README.md', undefined]])
      expect(disclosure).toHaveAttribute('aria-expanded', 'false')
      expect(screen.queryByText(/file contents loaded/)).not.toBeInTheDocument()
    } finally {
      unsubscribe()
    }
  })

  it('shows the real read line range from structured content', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'read',
          arguments: { path: 'src/chat/Lens.tsx' },
          structured_content: { path: 'src/chat/Lens.tsx', start_line: 1880, end_line: 1939 },
        })}
      />,
    )
    expect(screen.getByRole('button', { name: /Lens\.tsx L1880-1939/ })).toBeInTheDocument()
  })

  it('keeps line breaks and the trailing continuation notice in the expanded read result', async () => {
    const user = userEvent.setup()
    const content = Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join('\n')
    const notice = '[Showing lines 2261-2290 of 4818 (50KB limit). Use offset=2291 to continue.]'
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'read',
          arguments: { path: 'bot.py', offset: 2261 },
          result_preview: `bot.py — lines 2261-2290 of 4818\n${content}\n\n${notice}`,
          structured_content: {
            path: 'bot.py',
            content,
            total_lines: 4818,
            start_line: 2261,
            end_line: 2290,
            truncated: true,
            next_offset: 2291,
            warnings: [notice],
          },
        })}
      />,
    )
    await user.click(screen.getByRole('button', { name: /Read/ }))
    // getByText 默认会折叠空白做匹配，取到节点后再用原始 textContent 校验换行。
    const result = screen.getByText(/^2261\s+line 1/)
    const text = result.textContent ?? ''
    // 不再被 compact() 压成一行：前 12 行各占一行，其余折成计数，通知贴在末尾。
    expect(text.startsWith('2261  line 1\n2262  line 2\n')).toBe(true)
    expect(text).toContain('\n… 还有 18 行\n')
    expect(text.endsWith(notice)).toBe(true)
    expect(text).not.toContain('line 13')
  })

  it('keeps the error out of the collapsed row and shows it in the expanded detail', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          status: 'error',
          error: 'permission denied',
        })}
      />,
    )
    const button = screen.getByRole('button', { name: /Read/ })
    expect(within(button).queryByText(/permission denied/)).not.toBeInTheDocument()
    await user.click(button)
    expect(screen.getByText(/permission denied/)).toBeInTheDocument()
  })

  it('expands details when clicked', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          arguments: { path: 'README.md' },
        })}
        defaultOpen={false}
      />,
    )
    await user.click(screen.getByRole('button', { name: /Read/ }))
    expect(screen.getByText(i18n.zh.toolCardArgs)).toBeInTheDocument()
    expect(screen.getAllByText(/README\.md/).length).toBeGreaterThan(0)
  })

  it('labels details in the UI language instead of hardcoded Chinese', async () => {
    const user = userEvent.setup()
    render(
      <LangContext.Provider value="en">
        <ToolCallBlock
          toolCall={buildToolCall({
            arguments: { path: 'README.md' },
          })}
          defaultOpen={false}
        />
      </LangContext.Provider>,
    )
    await user.click(screen.getByRole('button', { name: /Read/ }))
    expect(screen.getByText(i18n.en.toolCardArgs)).toBeInTheDocument()
    expect(screen.queryByText(i18n.zh.toolCardArgs)).not.toBeInTheDocument()
  })

  it('keeps $ sequences from tool arguments intact in localized previews', async () => {
    const user = userEvent.setup()
    const query = "printf $'a\\n' $$ $&"
    render(
      <ToolCallBlock
        toolCall={buildToolCall({ toolName: 'grep', result_preview: '', arguments: { query } })}
        defaultOpen={false}
      />,
    )
    await user.click(screen.getByRole('button', { name: /Grep/ }))
    expect(screen.getByText(`搜索 ${query}`)).toBeInTheDocument()
  })

  it('uses the search pattern as the grep target', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'grep',
          result_preview: '',
          arguments: {
            query: 'ClaudeAgentClient',
            path: 'packages/server/src/server/agent/providers/claude/agent.ts',
          },
        })}
      />,
    )
    const button = screen.getByRole('button', { name: /Grep/ })
    expect(within(button).getByText('Grep')).toBeInTheDocument()
    expect(within(button).getByText('ClaudeAgentClient')).toBeInTheDocument()
    // 目标只取 pattern，不再把 scope 塞进折叠行
    expect(within(button).queryByText(/agent\.ts/)).not.toBeInTheDocument()
  })

  it('renders glob as "Glob <pattern> · <dir>"', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'glob',
          result_preview: '',
          arguments: { pattern: '**/*overlay*', path: 'src/lens' },
        })}
      />,
    )
    const button = screen.getByRole('button', { name: /Glob/ })
    expect(within(button).getByText('Glob')).toBeInTheDocument()
    expect(within(button).getByText('**/*overlay* · lens')).toBeInTheDocument()
  })

  it('falls back to stored grep argument preview when parsed arguments are unavailable', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'grep',
          result_preview: '',
          arguments: '{"query":',
          argumentPreview: '正在生成工具参数…',
          argumentsPreview: '正在生成工具参数…',
        })}
      />,
    )
    const button = screen.getByRole('button', { name: /Grep/ })
    expect(within(button).getByText(/正在生成工具参数/)).toBeInTheDocument()
  })

  it('does not dump present_artifacts draft json or character counts', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'present_artifacts',
          name: 'present_artifacts',
          source: 'native',
          status: 'pending',
          result_preview: '正在生成工具参数…已收到 92,353 字符',
          arguments: JSON.stringify({
            _kivioToolDraft: true,
            argumentChars: 92353,
            phase: 'generating_arguments',
            tool: 'present_artifacts',
          }),
          structured_content: {
            toolDraft: {
              argumentChars: 92353,
              phase: 'generating_arguments',
              toolName: 'present_artifacts',
            },
          },
        })}
      />,
    )
    expect(screen.getByText('present_artifacts')).toBeInTheDocument()
    expect(screen.queryByText(/92,353|92353|_kivioToolDraft|已收到/)).not.toBeInTheDocument()
  })

  it('shows the command as the bash target', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'run_command',
          result_preview: 'exit_code: 0',
          arguments: { command: 'npm test' },
        })}
      />,
    )
    const button = screen.getByRole('button', { name: /Run/ })
    expect(within(button).getByText('Run')).toBeInTheDocument()
    expect(within(button).getByText('npm test')).toBeInTheDocument()
    expect(within(button).queryByText(/exit_code/)).not.toBeInTheDocument()
  })

  it('updates a Claude Code Task row from live subagent events through completion', async () => {
    HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
    HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
    const user = userEvent.setup()
    const call = buildToolCall({ toolName: 'Task', source: 'external_cli', status: 'running', result_preview: '', arguments: { description: 'Inspect source', prompt: 'Read the code' } })
    const event = { parentConversationId: 'conv', parentRunId: 'run', parentToolCallId: call.id, taskId: 'child', name: 'Worker', depth: 1 }
    const { rerender } = render(<ToolCallBlock toolCall={call} />)
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    const running = mergeSubagentProgress(call, { ...event, status: 'running', preview: 'Inspecting', steps: ['read source'] })
    rerender(<ToolCallBlock toolCall={running} />)
    const card = screen.getByRole('button', { name: 'Inspect source Running' })
    await user.click(card)
    const dialog = within(screen.getByRole('dialog'))
    expect(dialog.getByText('Inspecting')).toBeVisible()
    expect(screen.queryByRole('button', { name: /^Inspect source 已/ })).not.toBeInTheDocument()
    const completed = mergeSubagentProgress(running, { ...event, status: 'completed', preview: 'Finished result' })
    rerender(<ToolCallBlock toolCall={completed} />)
    expect(screen.getByRole('button', { name: 'Inspect source Completed' })).toBe(card)
    expect(dialog.getByText('Finished result')).toBeVisible()
    // claude 停掉的后台子代理报 `stopped`。
    const stopped = mergeSubagentProgress(running, { ...event, status: 'stopped', preview: 'Inspect source' })
    rerender(<ToolCallBlock toolCall={stopped} />)
    expect(screen.getByRole('button', { name: 'Inspect source Cancelled' })).toBeInTheDocument()
  })

  it('renders a completed Claude Code Agent call with its reply in a details dialog', async () => {
    HTMLDialogElement.prototype.showModal ??= function () { this.setAttribute('open', '') }
    HTMLDialogElement.prototype.close ??= function () { this.removeAttribute('open') }
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Agent',
          source: 'external_cli',
          status: 'success',
          result_preview: '搜到 8 条本周 AI 资讯。',
          arguments: {
            description: '搜索最近 AI 资讯',
            prompt: '用 WebSearch 搜索最近两周的 AI 资讯',
            subagent_type: 'general-purpose',
          },
        })}
      />,
    )
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: '搜索最近 AI 资讯 Completed' }))
    const dialog = within(screen.getByRole('dialog'))
    expect(dialog.getByText('用 WebSearch 搜索最近两周的 AI 资讯')).toBeInTheDocument()
    expect(dialog.getByText('搜到 8 条本周 AI 资讯。')).toBeInTheDocument()
  })

  it('opens the advisor row to show its model, question and advice', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'advisor',
          source: 'native',
          status: 'success',
          structured_content: { type: 'advisor', model: 'opus', question: '该怎么办', advice: '这样做' },
        })}
      />,
    )
    const row = screen.getByRole('button', { name: 'Advisor 该怎么办', expanded: false })
    await user.click(row)
    expect(screen.getByText('opus')).toBeVisible()
    expect(screen.getByText('这样做')).toBeInTheDocument()
  })

  it.each(['automation_run', 'automation'])('renders %s as a tool row with live progress', async (toolName) => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName,
          source: 'native',
          status: 'running',
          arguments: { id: 'auto-1', ...(toolName === 'automation' ? { action: 'run' } : {}) },
          structured_content: {
            type: 'automation_run',
            automationId: 'auto-1',
            runId: 'run-9',
            name: '日报',
            nodes: [
              { nodeId: 't1', nodeType: 'trigger.schedule', status: 'success' },
              { nodeId: 'a1', nodeType: 'action.agent', status: 'running' },
            ],
          },
        })}
      />,
    )
    expect(screen.getByRole('button', { name: 'Run automation 日报 · 正在执行: action.agent', expanded: true })).toBeVisible()
    expect(screen.getByText('action.agent')).toBeInTheDocument()
    expect(screen.getByText('打开工作流')).toBeInTheDocument()
    await user.click(screen.getByText('打开工作流'))
    expect(window.location.hash).toBe('#chat/automations/auto-1')
  })

  it.each([
    ['automation', 'get', 'Get automation'],
    ['automation_get', undefined, 'Get automation'],
    ['schedule', 'update', '更新定时任务 · 调用已结束'],
    ['schedule_update', undefined, '更新定时任务 · 调用已结束'],
  ])('renders %s action %s with its label and target', (toolName, action, label) => {
    render(<ToolCallBlock toolCall={buildToolCall({ toolName, source: 'native', arguments: { action, id: 'task-17' } })} />)
    expect(screen.getByText(label)).toBeInTheDocument()
    expect(screen.getByText('task-17')).toBeInTheDocument()
  })

  it('opens the knowledge search row to show source passages', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'knowledge_search',
          source: 'native',
          status: 'success',
          arguments: { query: '替换翻译怎么工作' },
          structured_content: {
            hits: [
              { n: 1, docName: 'design.md', headingPath: '几何', score: 0.91, text: '命中片段内容' },
            ],
          },
        })}
      />,
    )
    await user.click(screen.getByRole('button', { name: 'Knowledge search 替换翻译怎么工作', expanded: false }))
    expect(screen.getByText('命中片段内容')).toBeInTheDocument()
    expect(screen.getByText('[1]')).toBeInTheDocument()
  })

  it('opens a built-in web search row to show clickable sources', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'web_search',
          source: 'native',
          status: 'success',
          arguments: JSON.stringify({ query: 'kivio release' }),
          structured_content: {
            type: 'builtin_web_search',
            provider: 'OpenAI',
            queries: ['kivio release'],
            citations: [
              { title: 'A 站', url: 'https://a.com' },
              {
                title: 'B 站',
                url: 'https://www.b.com',
                snippet: '关于 kivio 的发布说明',
                published_date: '2025-06-01',
              },
            ],
          },
        })}
      />,
    )
    expect(screen.queryByText('A 站')).not.toBeInTheDocument()
    await user.click(screen.getByRole('button', { name: 'Web search · OpenAI kivio release', expanded: false }))
    expect(screen.getByText('A 站')).toBeInTheDocument()
    expect(screen.getByText('a.com')).toBeInTheDocument()
    expect(screen.getByText(/b\.com · 2025-06-01/)).toBeInTheDocument() // www 前缀剥离 + 日期
    expect(screen.getByText('关于 kivio 的发布说明')).toBeInTheDocument()
    expect(screen.getByText(/2025-06-01/)).toBeInTheDocument()
    // 点来源行 → 浏览器打开（不导航 webview）。
    await user.click(screen.getByText('A 站'))
    expect(openExternal).toHaveBeenCalledWith('https://a.com')
  })

  it('opens a legacy search_web row to show third-party sources', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'search_web',
          source: 'native',
          status: 'success',
          arguments: JSON.stringify({ query: '天气' }),
          structured_content: {
            type: 'third_party_web_search',
            provider: 'Tavily',
            queries: ['天气'],
            citations: [
              {
                title: '气象台',
                url: 'https://weather.example/1',
                snippet: '今天晴',
                published_date: '2025-06-02',
              },
            ],
          },
        })}
      />,
    )
    await user.click(screen.getByRole('button', { name: 'Web search · Tavily 天气' }))
    expect(screen.getByText(/weather\.example/)).toBeInTheDocument()
    expect(screen.getByText('今天晴')).toBeInTheDocument()
  })

  it('opens citations returned by Kivio web search through the tool row', async () => {
    const user = userEvent.setup()
    render(<ToolCallBlock toolCall={buildToolCall({
      source: 'external_cli',
      toolName: 'mcp__Kivio-server__tool_call',
      arguments: JSON.stringify({ name: 'kivio_web_search', arguments: { query: 'Kivio manual' } }),
      structured_content: { kivioMcpResult: {
        provider: 'Tavily', queries: ['Kivio manual'], citations: [
          { title: 'Kivio reference', url: 'https://example.org/kivio', snippet: 'Start with the manual.' },
        ],
      } },
    })} />)
    await user.click(screen.getByRole('button', { name: 'Web search · Tavily Kivio manual' }))
    expect(screen.getByText('Start with the manual.')).toBeVisible()
    await user.click(screen.getByRole('button', { name: /Kivio reference/ }))
    expect(openExternal).toHaveBeenCalledWith('https://example.org/kivio')
  })

  it('shows the Kivio knowledge search query and source passages', async () => {
    const user = userEvent.setup()
    render(<ToolCallBlock toolCall={buildToolCall({
      source: 'external_cli',
      toolName: 'mcp__Kivio-server__kivio_knowledge_search',
      arguments: JSON.stringify({ query: 'Warranty period' }),
      result_preview: JSON.stringify({ structuredContent: { hits: [
        { n: 1, docName: 'Warranty.md', score: 0.96, text: 'Your warranty lasts two years.' },
      ] } }),
    })} />)
    await user.click(screen.getByRole('button', { name: 'Knowledge search Warranty period' }))
    expect(screen.getByText('Warranty.md')).toBeVisible()
    expect(screen.getByText('Your warranty lasts two years.')).toBeVisible()
  })

  it('shows the fetched URL and extracted content for a Kivio web fetch', async () => {
    const user = userEvent.setup()
    const url = 'https://example.org/manual'
    const envelope = { content: [{ type: 'text', text: 'Extracted manual text.' }], isError: false }
    render(<ToolCallBlock toolCall={buildToolCall({
      source: 'external_cli',
      toolName: 'Kivio-server.kivio_web_fetch',
      arguments: { url },
      result_preview: JSON.stringify(envelope),
    })} />)
    await user.click(screen.getByRole('button', { name: `Fetch ${url}` }))
    expect(screen.getByText('Extracted manual text.')).toBeVisible()
    expect(screen.queryByText(/"isError"/)).not.toBeInTheDocument()
  })

  it('shows the image prompt during a Kivio image generation call', () => {
    render(<ToolCallBlock toolCall={buildToolCall({
      source: 'external_cli',
      toolName: 'mcp__Kivio-server__tool_call',
      status: 'running',
      arguments: { name: 'kivio_generate_image', arguments: { prompt: 'A paper marigold' } },
      result_preview: undefined,
    })} />)
    expect(screen.getByRole('button', { name: 'Generate image A paper marigold' })).toBeVisible()
  })

  it('falls back to the plain result text when structured citations are absent', async () => {
    // 旧数据（structured 只有 provider / 外部 CLI 无 structured）→ 结果区原样展示文本。
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'web_search',
          source: 'native',
          status: 'success',
          arguments: JSON.stringify({ query: 'x' }),
          structured_content: { provider: 'Tavily' },
          result_preview: 'Web search context:\n[1] A\nURL: https://a.com',
        })}
      />,
    )
    await user.click(screen.getByRole('button', { name: 'Web search · Tavily x' }))
    expect(screen.getByText(/Web search context/)).toBeInTheDocument()
    expect(screen.getByText(/URL: https:\/\/a\.com/)).toBeInTheDocument()
  })

  // ---- 外部 CLI（claude Code）的内置工具：名字 PascalCase + 字段名 file_path ----
  //
  // 两处**各自独立**的错配：工具名不归一化（switch 分支写的是小写）、参数字段名只读
  // `path`（claude 用 `file_path`）。两者任一没修，折叠行都会退到
  // `previewValue(arguments)` —— 一坨 220 字符截断的 JSON，完全不可扫读。

  it('maps claude PascalCase Read + file_path to the verb/target row', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Read',
          source: 'external_cli',
          arguments: JSON.stringify({ file_path: 'E:/proj/src/chat/Chat.tsx' }),
        })}
      />,
    )
    expect(screen.getByRole('button', { name: 'Read' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /Chat\.tsx/ })).toHaveTextContent('Chat.tsx')
    // 修复前的症状：整个参数 JSON 落在折叠行上。
    expect(screen.queryByText(/file_path/)).not.toBeInTheDocument()
  })

  it('shows live dsh subagent steps instead of a frozen 运行中', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'subagent',
          source: 'external_cli',
          status: 'running',
          arguments: {
            description: '搜索最新AI资讯',
            prompt: '去网上搜最近的模型发布',
          },
          structured_content: {
            backgroundTaskId: 'child-9',
            subagentProgress: {
              taskId: 'child-9',
              status: 'running',
              preview: '正在检索…',
              steps: ['web_search 最新AI资讯'],
            },
          },
        })}
      />,
    )
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Running/ }))
    expect(screen.getByText('web_search 最新AI资讯')).toBeInTheDocument()
    expect(screen.queryByText('Running…')).not.toBeInTheDocument()
  })

  it('keeps a dsh background subagent launch as running, not completed', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'subagent',
          source: 'external_cli',
          status: 'success',
          arguments: {
            description: '搜索最新AI资讯',
            prompt: '去网上搜最近的模型发布',
          },
          result_preview: 'started subagent 018b08fc-ee7f-4ea5-b77c-9c5d1c6ecf50',
        })}
      />,
    )
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Running/ }))
    expect(within(screen.getByRole('dialog')).getByText('Running')).toBeInTheDocument()
    expect(screen.queryByText('Completed')).not.toBeInTheDocument()
    expect(screen.queryByText(/started subagent/)).not.toBeInTheDocument()
  })

  it('keeps a dsh one-shot background subagent job receipt as running', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'subagent',
          source: 'external_cli',
          status: 'success',
          arguments: {
            description: '搜索最新AI资讯',
            prompt: '去网上搜最近的模型发布',
          },
          result_preview: 'started background subagent job job_9',
        })}
      />,
    )
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Running/ }))
    expect(within(screen.getByRole('dialog')).getByText('Running')).toBeInTheDocument()
    expect(screen.queryByText('Completed')).not.toBeInTheDocument()
    expect(screen.queryByText(/started background subagent job/)).not.toBeInTheDocument()
  })

  it('renders a dsh subagent call in the shared timeline', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'subagent',
          source: 'external_cli',
          status: 'running',
          arguments: {
            description: '读协议',
            prompt: '把 dsh 的 session 事件对上 Kivio',
          },
        })}
      />,
    )
    expect(screen.queryByText('SUBAGENT')).not.toBeInTheDocument()
    fireEvent.click(screen.getByRole('button', { name: /Running/ }))
    expect(screen.getByRole('dialog', { name: '读协议' })).toBeVisible()
  })

  it('maps dsh str_replace_editor and job_output off the raw JSON row', () => {
    const { unmount } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'str_replace_editor',
          source: 'external_cli',
          arguments: JSON.stringify({
            command: 'str_replace',
            path: 'E:/proj/src/chat/segments.ts',
            old_str: 'a',
            new_str: 'b',
          }),
        })}
      />,
    )
    expect(screen.getByRole('button', { name: 'Edit' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /segments\.ts/ })).toHaveTextContent('segments.ts')
    expect(screen.queryByText(/str_replace_editor/)).not.toBeInTheDocument()
    unmount()

    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'job_output',
          source: 'external_cli',
          arguments: JSON.stringify({ job_id: 'job_12' }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Run')).toBeInTheDocument()
    expect(within(button).getByText('job_12')).toBeInTheDocument()
  })

  it('renders historical run_python as a generic tool row, not a PYTHON card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'run_python',
          source: 'native',
          arguments: JSON.stringify({ code: 'print(1)' }),
          result_preview: '1',
        })}
      />,
    )
    expect(screen.queryByText('PYTHON')).not.toBeInTheDocument()
    const button = screen.getByRole('button')
    expect(within(button).getByText('run_python')).toBeInTheDocument()
  })

  it('maps dsh run_code to Run, not the raw name', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'run_code',
          source: 'external_cli',
          arguments: JSON.stringify({ code: 'console.log(1)' }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Run')).toBeInTheDocument()
    expect(within(button).queryByText(/run_code/)).not.toBeInTheDocument()
  })

  it('maps dsh pwsh to Run + the description, not the raw JSON', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'pwsh',
          source: 'external_cli',
          arguments: JSON.stringify({
            command: 'python -X utf8 -c "print(1)"',
            description: 'Show sheet structure of three Excel files',
          }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Run')).toBeInTheDocument()
    expect(within(button).getByText('Show sheet structure of three Excel files')).toBeInTheDocument()
    expect(within(button).queryByText(/pwsh/)).not.toBeInTheDocument()
    expect(within(button).queryByText(/"command"/)).not.toBeInTheDocument()
  })

  it('strips the pwsh.exe -Command wrapper from the inline command', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'pwsh',
          source: 'external_cli',
          arguments: JSON.stringify({
            command: '"C:\\Users\\Z\\AppData\\Local\\Microsoft\\WindowsApps\\pwsh.exe" -Command "git log --oneline -5"',
          }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('git log --oneline -5')).toBeInTheDocument()
    expect(within(button).queryByText(/pwsh\.exe/)).not.toBeInTheDocument()
  })

  it('maps claude Bash to Run + the command', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Bash',
          source: 'external_cli',
          arguments: JSON.stringify({ command: 'npm run typecheck', description: 'Typecheck' }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Run')).toBeInTheDocument()
    expect(within(button).getByText('Typecheck')).toBeInTheDocument()
  })

  it('maps claude Grep / Glob to their pattern targets', () => {
    const { unmount } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Grep',
          source: 'external_cli',
          arguments: JSON.stringify({ pattern: 'kill_process_group', path: 'src-tauri' }),
        })}
      />,
    )
    let button = screen.getByRole('button')
    expect(within(button).getByText('Grep')).toBeInTheDocument()
    expect(within(button).getByText('kill_process_group')).toBeInTheDocument()
    unmount()

    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Glob',
          source: 'external_cli',
          arguments: JSON.stringify({ pattern: '**/*.rs', path: 'src-tauri/src' }),
        })}
      />,
    )
    button = screen.getByRole('button')
    expect(within(button).getByText('Glob')).toBeInTheDocument()
    expect(within(button).getByText(/\*\*\/\*\.rs/)).toBeInTheDocument()
  })

  it('maps claude Edit (old_string/new_string) to Edit + the file basename', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Edit',
          source: 'external_cli',
          arguments: JSON.stringify({
            file_path: 'src-tauri/src/external_agents/run.rs',
            old_string: 'let _ = spawned.child.start_kill();',
            new_string: 'kill_agent_process_tree(&mut spawned.child);',
          }),
        })}
      />,
    )
    expect(screen.getByRole('button', { name: 'Edit' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: /run\.rs/ })).toHaveTextContent('run.rs')
  })

  // claude 的问用户走的是它自己的工具名。认不出来 = 渲染成普通工具卡（一坨 JSON），
  // 而不是这行「等待你回答」的痕迹 —— 整张可作答的面板吊在输入框上方，见 AskUserBlock.test。
  it('renders claude AskUserQuestion as the inline ask-user trace', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'AskUserQuestion',
          source: 'external_cli',
          status: 'running',
          structured_content: {
            askUser: {
              phase: 'awaiting',
              questions: [{
                id: '0',
                prompt: '用哪种方式重试？',
                options: [{ id: '0', label: '指数退避' }, { id: '1', label: '立即重试' }],
                allow_multiple: false,
                allow_custom: true,
              }],
              answers: {},
            },
          },
        })}
      />,
    )
    expect(screen.getByText(/Waiting for your answer/)).toBeInTheDocument()
    // 消息流里不该出现第二份可点的选项（会和面板抢焦点、也能被点两次）。
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
    expect(screen.queryByText('指数退避')).not.toBeInTheDocument()
  })

  it('does not treat claude ExitPlanMode as the ask-user card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'ExitPlanMode',
          source: 'external_cli',
          status: 'running',
          arguments: { plan: '先改测试再改实现。' },
        })}
      />,
    )
    expect(screen.queryByText(/Waiting for your answer/)).not.toBeInTheDocument()
    expect(screen.queryByText(/Waiting for confirmation/)).not.toBeInTheDocument()
  })

  it('renders dsh exit_plan_mode as the ask-user card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'exit_plan_mode',
          source: 'external_cli',
          status: 'running',
          structured_content: {
            askUser: {
              phase: 'awaiting',
              questions: [{
                id: 'plan',
                prompt: '按这份计划执行？',
                options: [{ id: '0', label: '执行' }, { id: '1', label: '再改改' }],
                allow_multiple: false,
                allow_custom: true,
              }],
              answers: {},
            },
          },
        })}
      />,
    )
    expect(screen.getByText(/Waiting for your answer/)).toBeInTheDocument()
  })

  it('renders dsh ask_user_question as the same inline ask-user trace', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'ask_user_question',
          source: 'external_cli',
          status: 'running',
          structured_content: {
            askUser: {
              phase: 'awaiting',
              questions: [{
                id: 'runtime',
                prompt: '用哪个运行时？',
                options: [{ id: '0', label: 'Bun' }, { id: '1', label: 'Node' }],
                allow_multiple: false,
                allow_custom: true,
              }],
              answers: {},
            },
          },
        })}
      />,
    )
    expect(screen.getByText(/Waiting for your answer/)).toBeInTheDocument()
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
  })

  it('maps claude WebFetch / TodoWrite through the snake_case aliases', () => {
    const { unmount } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'WebFetch',
          source: 'external_cli',
          arguments: JSON.stringify({ url: 'https://example.com/docs', prompt: 'summarize' }),
        })}
      />,
    )
    let button = screen.getByRole('button')
    expect(within(button).getByText('Fetch')).toBeInTheDocument()
    expect(within(button).getByText(/example\.com\/docs/)).toBeInTheDocument()
    unmount()

    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'TodoWrite',
          source: 'external_cli',
          arguments: JSON.stringify({
            todos: [
              { content: 'a', status: 'completed' },
              { content: 'b', status: 'pending' },
            ],
          }),
        })}
      />,
    )
    button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('1/2')).toBeInTheDocument()
  })

  it('renders dsh todo_write as the same todo card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'todo_write',
          source: 'external_cli',
          arguments: JSON.stringify({
            todos: [
              { content: '读协议', status: 'completed' },
              { content: '接线', status: 'in_progress' },
            ],
          }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('1/2')).toBeInTheDocument()
  })

  it('shows a cleared native todo_write as all done, counting from its arguments', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'todo_write',
          source: 'native',
          status: 'success',
          arguments: JSON.stringify({
            todos: [
              { content: '读协议', status: 'completed' },
              { content: '接线', status: 'completed' },
              { content: '旧方案', status: 'cancelled' },
            ],
          }),
          structured_content: { todoState: { items: [], updated_at: 1 }, cleared: true },
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('2/2')).toBeInTheDocument()
  })

  it('renders claude TaskCreate / TaskUpdate as readable task rows', () => {
    const { unmount } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'TaskCreate',
          source: 'external_cli',
          arguments: JSON.stringify({
            subject: 'Phase 0：安装 .NET 10 SDK',
            activeForm: '安装 .NET 10 SDK',
          }),
        })}
      />,
    )
    let button = screen.getByRole('button')
    expect(within(button).getByText('Create task')).toBeInTheDocument()
    expect(within(button).getByText('Phase 0：安装 .NET 10 SDK')).toBeInTheDocument()
    unmount()

    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'TaskUpdate',
          source: 'external_cli',
          arguments: JSON.stringify({ taskId: '1', status: 'in_progress' }),
        })}
      />,
    )
    button = screen.getByRole('button')
    expect(within(button).getByText('Update task')).toBeInTheDocument()
    expect(within(button).getByText(/进行中/)).toBeInTheDocument()
    expect(within(button).getByText(/1/)).toBeInTheDocument()
  })

  it('renders claude TaskCreate with todoState as the shared todo card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'TaskCreate',
          source: 'external_cli',
          status: 'success',
          arguments: JSON.stringify({ subject: '整理工作目录文件' }),
          structured_content: {
            subject: '整理工作目录文件',
            todoState: {
              items: [
                { id: '1', content: '整理工作目录文件', status: 'pending' },
                { id: '2', content: '写一个示例脚本', status: 'pending' },
              ],
              updated_at: 1,
            },
          },
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('0/2')).toBeInTheDocument()
  })

  it('renders antigravity update_steps as the shared todo card while running and after completion', () => {
    const frame = {
      sessionUpdate: 'tool_call',
      name: 'update_steps',
      title: 'Run update_steps',
      kind: 'other',
      rawInput: {
        steps: [
          { title: 'Inspect adapter', status: 'done' },
          { title: 'Wire todo bar', status: 'in_progress' },
          { title: 'Skip old path', status: 'skipped' },
        ],
      },
    }
    const { rerender } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Run update_steps',
          source: 'external_cli',
          status: 'running',
          arguments: JSON.stringify(frame),
          structured_content: frame,
        })}
      />,
    )
    let button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('1/2')).toBeInTheDocument()

    rerender(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'Run update_steps',
          source: 'external_cli',
          status: 'success',
          arguments: JSON.stringify(frame),
          structured_content: {
            ...frame,
            todoState: {
              items: [
                { id: 'acp-step-1', content: 'Inspect adapter', status: 'completed' },
                { id: 'acp-step-2', content: 'Wire todo bar', status: 'completed' },
                { id: 'acp-step-3', content: 'Skip old path', status: 'cancelled' },
              ],
              updated_at: 2,
            },
          },
        })}
      />,
    )
    button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('2/2')).toBeInTheDocument()
  })

  it('renders opencode todowrite with late title replacement as the shared todo card', () => {
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: '1 todos',
          source: 'external_cli',
          status: 'success',
          arguments: JSON.stringify({
            sessionUpdate: 'tool_call_update',
            title: '1 todos',
            rawOutput: {
              metadata: {
                todos: [
                  { id: '1', content: 'Inspect ACP', status: 'completed' },
                  { id: '2', content: 'Wire todowrite', status: 'in_progress' },
                ],
              },
            },
          }),
          structured_content: {
            sessionUpdate: 'tool_call_update',
            title: '1 todos',
            todoState: {
              items: [
                { id: '1', content: 'Inspect ACP', status: 'completed' },
                { id: '2', content: 'Wire todowrite', status: 'in_progress' },
              ],
              updated_at: 3,
            },
          },
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Update todos')).toBeInTheDocument()
    expect(within(button).getByText('1/2')).toBeInTheDocument()
  })

  it('formats MCP tool names with integration prefix while preserving tool case', () => {
    // 归一化只用于 switch 匹配。MCP 工具名的大小写有意义，去前缀后仍需保留原大小写。
    const { container } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'mcp__notion__searchPages',
          source: 'mcp',
          arguments: JSON.stringify({ q: 'kivio' }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Notion · searchPages')).toBeInTheDocument()
    expect(within(button).getByText('kivio')).toBeInTheDocument()
    expect(container.querySelector('svg[data-tool-icon="notion-brand"]')).toBeVisible()
  })

  it('renders Codex wrapped MCP calls with brand icon, semantic parameter summary, and structured expanded args', async () => {
    const user = userEvent.setup()
    const { container } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'mcp__codex_apps__github.search_branches',
          source: 'external_cli',
          arguments: JSON.stringify({
            owner: 'ZMGID',
            page_size: 3,
            query: 'main',
            repo_name: 'eastforce-web',
          }),
          result_preview: JSON.stringify({
            content: [{ type: 'text', text: 'main (default)' }],
          }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('GitHub · search_branches')).toBeInTheDocument()
    expect(within(button).getByText('ZMGID/eastforce-web · main')).toBeInTheDocument()
    expect(button).toHaveAttribute('title', 'MCP · GitHub · search_branches')
    expect(container.querySelector('svg[data-tool-icon="github-brand"]')).toBeVisible()
    expect(within(button).queryByText(/mcp__codex_apps__/)).not.toBeInTheDocument()
    expect(within(button).queryByText(/page_size/)).not.toBeInTheDocument()

    await user.click(button)
    expect(screen.getByText('MCP · GitHub · search_branches')).toBeVisible()
    expect(screen.getByText('repo_name')).toBeVisible()
    expect(screen.getByText('eastforce-web')).toBeVisible()
    expect(screen.getByText('main (default)')).toBeVisible()
  })

  it('uses the dedicated MCP icon for non-brand external CLI and ACP MCP calls, even when tool name collides with a builtin', () => {
    const { container: c1 } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'mcp__context7__query-docs',
          source: 'external_cli',
          arguments: { libraryId: '/vercel/next.js', query: 'app router' },
        })}
      />,
    )
    expect(screen.getByText('Context7 · query-docs')).toBeVisible()
    expect(screen.getByText('app router · /vercel/next.js')).toBeVisible()
    expect(c1.querySelector('svg[data-tool-icon="mcp"]')).toBeVisible()

    const { container: c2 } = render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'mcp__acme-docs__read_file',
          source: 'external_cli',
          arguments: { path: 'guide/intro.md' },
        })}
      />,
    )
    expect(screen.getByText('Acme Docs · read_file')).toBeVisible()
    expect(screen.getByText('guide/intro.md')).toBeVisible()
    expect(c2.querySelector('svg[data-tool-icon="mcp"]')).toBeVisible()
    expect(c2.querySelector('svg[data-tool-icon="read"]')).toBeNull()
    expect(screen.queryByRole('button', { name: /打开文件|Open file/i })).toBeNull()
  })

  it('still renders Kivio native snake_case tools unchanged', () => {
    // 归一化不得让原生工具落空：`read_file` / `search_files` 等必须仍命中各自分支。
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'search_files',
          source: 'native',
          arguments: JSON.stringify({ query: 'usage_parts_all_zero', path: 'src-tauri' }),
        })}
      />,
    )
    const button = screen.getByRole('button')
    expect(within(button).getByText('Grep')).toBeInTheDocument()
    expect(within(button).getByText('usage_parts_all_zero')).toBeInTheDocument()
  })

  it('shows a collapsible thumbnail row for image reads', async () => {
    const user = userEvent.setup()
    render(
      <ToolCallBlock
        toolCall={buildToolCall({
          toolName: 'read',
          arguments: { paths: ['/tmp/a.png', '/tmp/b.jpg'] },
          structured_content: { type: 'image_read', count: 2 },
          artifacts: [
            { name: 'a.png', path: '/tmp/a.png', mime_type: 'image/png', data_url: '' },
            { name: 'b.jpg', path: '/tmp/b.jpg', mime_type: 'image/jpeg', data_url: '' },
          ],
        })}
      />,
    )
    const header = screen.getByRole('button', { name: /Viewed 2 images/ })
    expect(header).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryByRole('button', { name: '预览图片' })).not.toBeInTheDocument()

    await user.click(header)
    expect(header).toHaveAttribute('aria-expanded', 'true')
    expect(await screen.findAllByRole('button', { name: '预览图片' })).toHaveLength(2)
  })

  describe('local CLI tool adaptation (Grok / Codex / Claude Code / Antigravity)', () => {
    it('renders Grok X search with the X icon, clean label, and query from rawInput or title', () => {
      const frame = {
        sessionUpdate: 'tool_call',
        title: 'X search:',
        kind: 'other',
        rawInput: { query: 'xai grok 4.7' },
        _meta: { 'x.ai/tool': { namespace: 'grok_build', name: 'x_search', kind: 'search' } },
      }
      const { container, rerender } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: 'X search:',
            source: 'external_cli',
            arguments: frame,
            structured_content: frame,
          })}
        />,
      )
      expect(screen.getByText('X search', { exact: true })).toBeVisible()
      expect(screen.getByText('xai grok 4.7')).toBeVisible()
      expect(container.querySelector('svg[data-tool-icon="x-brand"]')).toBeVisible()

      const titleOnlyFrame = { sessionUpdate: 'tool_call', title: 'X search: lab announcements', kind: 'other' }
      rerender(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: 'X search: lab announcements',
            source: 'external_cli',
            arguments: titleOnlyFrame,
            structured_content: titleOnlyFrame,
          })}
        />,
      )
      expect(screen.getByText('X search', { exact: true })).toBeVisible()
      expect(screen.getByText('lab announcements')).toBeVisible()
      expect(container.querySelector('svg[data-tool-icon="x-brand"]')).toBeVisible()
    })

    it.each([
      {
        label: 'Web search',
        target: 'latest benchmarks',
        icon: 'svg[data-tool-icon="web-search"]',
        toolCall: {
          toolName: 'Web search:',
          arguments: { sessionUpdate: 'tool_call', title: 'Web search:', rawInput: { queries: ['latest benchmarks'] } },
        },
      },
      {
        label: 'Fetch',
        target: 'https://x.ai/news',
        icon: 'svg[data-tool-icon="fetch"]',
        toolCall: {
          toolName: 'Fetch: https://x.ai/news',
          arguments: { sessionUpdate: 'tool_call', title: 'Fetch: https://x.ai/news', kind: 'fetch' },
        },
      },
      {
        label: 'Grep',
        target: 'canonicalToolName',
        icon: 'svg[data-tool-icon="search"]',
        toolCall: {
          toolName: 'hashline_grep',
          arguments: {
            sessionUpdate: 'tool_call',
            title: 'Grep',
            rawInput: { search_term: 'canonicalToolName' },
            _meta: { 'x.ai/tool': { namespace: 'grok_build', name: 'hashline_grep' } },
          },
        },
      },
      {
        label: 'Generate image',
        target: 'a sunlit desk',
        icon: 'svg[data-tool-icon="image-gen"]',
        toolCall: {
          toolName: 'imagine: a sunlit desk',
          arguments: { sessionUpdate: 'tool_call', title: 'imagine: a sunlit desk' },
        },
      },
      {
        label: 'Edit image',
        target: 'warm lighting',
        icon: 'svg[data-tool-icon="image-edit"]',
        toolCall: {
          toolName: 'imagine-edit: warm lighting',
          arguments: { sessionUpdate: 'tool_call', title: 'imagine-edit: warm lighting' },
        },
      },
      {
        label: 'Generate video',
        target: 'pan across studio',
        icon: 'svg[data-tool-icon="video"]',
        toolCall: {
          toolName: 'reference-to-video: pan across studio',
          arguments: { sessionUpdate: 'tool_call', title: 'reference-to-video: pan across studio' },
        },
      },
      {
        label: 'View image',
        target: 'shot.png',
        icon: 'svg[data-tool-icon="lens"]',
        toolCall: {
          toolName: 'view_image',
          arguments: { path: '/tmp/shot.png' },
        },
      },
      {
        label: 'Memory search',
        target: 'user preferences',
        icon: 'svg[data-tool-icon="memory"]',
        toolCall: {
          toolName: 'Memory search: user preferences',
          arguments: { sessionUpdate: 'tool_call', title: 'Memory search: user preferences' },
        },
      },
      {
        label: 'LSP',
        target: 'definition · segments.ts',
        icon: 'svg[data-tool-icon="symbol"]',
        toolCall: {
          toolName: 'lsp',
          arguments: { operation: 'definition', filePath: 'src/chat/segments.ts' },
        },
      },
    ])('adapts Grok tool $label', ({ label, target, icon, toolCall }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            source: 'external_cli',
            structured_content: toolCall.arguments as Record<string, unknown>,
            ...toolCall,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
    })

    it.each([
      { toolName: 'image_generation', args: { prompt: 'an isometric icon' }, label: 'Generate image', target: 'an isometric icon', icon: 'svg[data-tool-icon="image-gen"]' },
      { toolName: 'sleep', args: { durationMs: 1500 }, label: 'Wait', target: '1.5 秒', icon: 'svg[data-tool-icon="schedule"]' },
      { toolName: 'clock', args: { currentTime: '2026-12-01T01:00:00Z' }, label: 'Clock', target: '2026-12-01T01:00:00Z', icon: 'svg[data-tool-icon="schedule"]' },
      { toolName: 'web_search', args: { action: 'openPage', url: 'https://openai.com/docs', query: 'https://openai.com/docs' }, label: 'Fetch', target: 'https://openai.com/docs', icon: 'svg[data-tool-icon="fetch"]' },
      { toolName: 'web_search', args: { action: 'findInPage', pattern: 'ThreadItem', url: 'https://developers.openai.com/codex' }, label: 'Find in page', target: 'ThreadItem · developers.openai.com', icon: 'svg[data-tool-icon="search"]' },
      { toolName: 'Bash', args: { command: 'sed -n 1,40p src/app.ts', commandActions: [{ type: 'read', path: 'src/app.ts' }] }, label: 'Read', target: 'app.ts', icon: 'svg[data-tool-icon="read"]' },
      { toolName: 'Bash', args: { command: 'rg TODO src', commandActions: [{ type: 'search', query: 'TODO', path: 'src' }] }, label: 'Grep', target: 'TODO', icon: 'svg[data-tool-icon="search"]' },
      { toolName: 'apply_patch', args: { file_path: 'src/lib.rs' }, label: 'Edit', target: 'lib.rs', icon: 'svg[data-tool-icon="edit"]' },
    ])('adapts Codex tool $toolName -> $label', ({ toolName, args, label, target, icon }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName,
            source: 'external_cli',
            arguments: args,
            structured_content: args,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
    })

    it.each([
      { toolName: 'NotebookRead', args: { notebook_path: 'analysis/exp.ipynb' }, label: 'Read', target: 'exp.ipynb', icon: 'svg[data-tool-icon="read"]' },
      { toolName: 'ToolSearch', args: { query: 'select:Read,Edit' }, label: 'Tool search', target: 'select:Read,Edit', icon: 'svg[data-tool-icon="search"]' },
      { toolName: 'EnterPlanMode', args: {}, label: 'Enter plan mode', target: '', icon: 'svg[data-tool-icon="plan"]' },
      { toolName: 'CronCreate', args: { cron: '0 9 * * *' }, label: 'Create cron', target: '0 9 * * *', icon: 'svg[data-tool-icon="schedule"]' },
      { toolName: 'EnterWorktree', args: { name: 'fix-cli-tools' }, label: 'Enter worktree', target: 'fix-cli-tools', icon: 'svg[data-tool-icon="worktree"]' },
      { toolName: 'Monitor', args: { description: 'Watch build logs' }, label: 'Monitor', target: 'Watch build logs', icon: 'svg[data-tool-icon="monitor"]' },
      { toolName: 'ReadMcpResourceTool', args: { server: 'docs', uri: 'file:///guide.md' }, label: 'Read MCP resource', target: 'docs · file:///guide.md', icon: 'svg[data-tool-icon="mcp"]' },
    ])('adapts Claude Code tool $toolName -> $label', ({ toolName, args, label, target, icon }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName,
            source: 'external_cli',
            arguments: args,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      if (target) expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
    })

    it.each([
      {
        title: 'Run replace_file_content',
        rawInput: { TargetFile: '/repo/src/chat/segments.ts', TargetContent: 'a', ReplacementContent: 'b\nc' },
        label: 'Edit',
        target: 'segments.ts',
        icon: 'svg[data-tool-icon="edit"]',
      },
      {
        title: 'Running view_file_outline',
        rawInput: { AbsolutePath: '/repo/src/chat/ToolCallBlock.tsx' },
        label: 'File outline',
        target: 'ToolCallBlock.tsx',
        icon: 'svg[data-tool-icon="outline"]',
      },
      {
        title: 'Run read_url_content',
        rawInput: { Url: 'https://antigravity.google/docs' },
        label: 'Fetch',
        target: 'https://antigravity.google/docs',
        icon: 'svg[data-tool-icon="fetch"]',
      },
      {
        title: 'Run browser_subagent',
        rawInput: { TaskName: 'Check release notes' },
        label: 'Browser',
        target: 'Check release notes',
        icon: 'svg[data-tool-icon="browser"]',
      },
      {
        title: 'Run update_focus',
        rawInput: { focus: 'Running unit tests' },
        label: 'Focus',
        target: 'Running unit tests',
        icon: 'svg[data-tool-icon="goal"]',
      },
      {
        title: 'Run generate_image',
        rawInput: { Prompt: 'minimalist X icon' },
        label: 'Generate image',
        target: 'minimalist X icon',
        icon: 'svg[data-tool-icon="image-gen"]',
      },
      {
        title: 'Run send_message',
        rawInput: { Recipient: 'child-conv-1', Message: 'Continue checking ADR-0007' },
        label: 'Send message',
        target: 'child-conv-1 · Continue checking ADR-0007',
        icon: 'svg[data-tool-icon="send"]',
      },
      {
        title: 'Run define_subagent',
        rawInput: { Name: 'doc-auditor', Description: 'Audit docs' },
        label: 'Define subagent',
        target: 'doc-auditor',
        icon: 'svg[data-tool-icon="agent"]',
      },
      {
        title: 'Run manage_subagents',
        rawInput: { Action: 'kill', ConversationIds: ['child-1', 'child-2'] },
        label: 'Manage subagents',
        target: 'kill · child-1 · child-2',
        icon: 'svg[data-tool-icon="agent"]',
      },
    ])('adapts Antigravity tool $title -> $label', ({ title, rawInput, label, target, icon }) => {
      const frame = { sessionUpdate: 'tool_call', title, kind: 'other', rawInput }
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: title,
            source: 'external_cli',
            arguments: frame,
            structured_content: frame,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
    })

    it.each([
      { cli: 'Kimi', toolName: 'SearchWeb', args: { query: 'moonshot kimi acp' }, label: 'Web search', target: 'moonshot kimi acp', icon: 'svg[data-tool-icon="web-search"]' },
      { cli: 'Kimi', toolName: 'FetchURL', args: { url: 'https://platform.moonshot.cn/docs' }, label: 'Fetch', target: 'https://platform.moonshot.cn/docs', icon: 'svg[data-tool-icon="fetch"]' },
      { cli: 'Kimi', toolName: 'StrReplaceFile', args: { path: 'src/chat/segments.ts', old_string: 'a', new_string: 'b' }, label: 'Edit', target: 'segments.ts', icon: 'svg[data-tool-icon="edit"]' },
      { cli: 'Kimi', toolName: 'SetTodoList', args: { todos: [{ title: 'One', status: 'done' }, { title: 'Two', status: 'pending' }] }, label: 'Update todos', target: '1/2', icon: 'svg[data-tool-icon="tasks"]' },
      { cli: 'Kimi', toolName: 'WaitFor', args: { task_ids: ['a', 'b'] }, label: 'Wait tasks', target: '2 tasks', icon: 'svg[data-tool-icon="schedule"]' },
      { cli: 'Kimi', toolName: 'NotifyUser', args: { title: 'Build finished' }, label: 'Notify', target: 'Build finished', icon: 'svg[data-tool-icon="notify"]' },
      { cli: 'Gemini', toolName: 'google_web_search', args: { query: 'gemini cli acp' }, label: 'Google search', target: 'gemini cli acp', icon: 'svg[data-tool-icon="google-brand"]' },
      { cli: 'Gemini', toolName: 'read_many_files', args: { paths: ['a.ts', 'b.ts'] }, label: 'Read', target: '2 个文件', icon: 'svg[data-tool-icon="read"]' },
      { cli: 'Gemini', toolName: 'replace', args: { file_path: 'src/app.ts', old_string: 'x', new_string: 'y' }, label: 'Edit', target: 'app.ts', icon: 'svg[data-tool-icon="edit"]' },
      { cli: 'Gemini', toolName: 'list_directory', args: { dir_path: 'src/chat' }, label: 'List', target: 'src/chat', icon: 'svg[data-tool-icon="folder"]' },
      { cli: 'Gemini', toolName: 'run_shell_command', args: { command: 'npm test' }, label: 'Run', target: 'npm test', icon: 'svg[data-tool-icon="terminal"]' },
      { cli: 'Gemini', toolName: 'activate_skill', args: { name: 'caveman' }, label: 'Activate skill', target: 'caveman', icon: 'svg[data-tool-icon="skill"]' },
      { cli: 'Gemini', toolName: 'update_topic', args: { topic: 'CLI tool normalization' }, label: 'Update topic', target: 'CLI tool normalization', icon: 'svg[data-tool-icon="goal"]' },
      { cli: 'OpenCode', toolName: 'list', args: { path: 'src-tauri' }, label: 'List', target: 'src-tauri', icon: 'svg[data-tool-icon="folder"]' },
      { cli: 'OpenCode', toolName: 'codesearch', args: { query: 'canonicalToolName' }, label: 'Code search', target: 'canonicalToolName', icon: 'svg[data-tool-icon="search"]' },
      { cli: 'OpenCode', toolName: 'todoread', args: {}, label: 'Read todos', target: '', icon: 'svg[data-tool-icon="tasks"]' },
      { cli: 'OpenCode', toolName: 'plan_enter', args: {}, label: 'Enter plan mode', target: '', icon: 'svg[data-tool-icon="plan"]' },
      { cli: 'OpenCode', toolName: 'batch', args: { tool_calls: [{}, {}, {}] }, label: 'Batch', target: '3 calls', icon: 'svg[data-tool-icon="batch"]' },
      { cli: 'Hermes', toolName: 'terminal', args: { command: 'cargo check' }, label: 'Run', target: 'cargo check', icon: 'svg[data-tool-icon="terminal"]' },
      { cli: 'Hermes', toolName: 'web_extract', args: { urls: ['https://nousresearch.com'] }, label: 'Fetch', target: 'https://nousresearch.com', icon: 'svg[data-tool-icon="fetch"]' },
      { cli: 'Hermes', toolName: 'execute_code', args: { language: 'python' }, label: 'Run code', target: 'python', icon: 'svg[data-tool-icon="eval"]' },
      { cli: 'Hermes', toolName: 'memory', args: { action: 'add', key: 'preferred_lang' }, label: 'Memory', target: 'add · preferred_lang', icon: 'svg[data-tool-icon="memory"]' },
      { cli: 'Hermes', toolName: 'session_search', args: { query: 'acp replay' }, label: 'Search sessions', target: 'acp replay', icon: 'svg[data-tool-icon="search"]' },
      { cli: 'Hermes', toolName: 'skill_view', args: { name: 'web-research' }, label: 'View skill', target: 'web-research', icon: 'svg[data-tool-icon="skill"]' },
      { cli: 'Hermes', toolName: 'vision_analyze', args: { path: '/tmp/chart.png' }, label: 'Vision', target: 'chart.png', icon: 'svg[data-tool-icon="lens"]' },
      { cli: 'Hermes', toolName: 'process_manage', args: { action: 'poll', session_id: 'proc-1' }, label: 'Manage task', target: 'poll · proc-1', icon: 'svg[data-tool-icon="terminal"]' },
      { cli: 'dsh', toolName: 'schedule_view', args: { id: 'daily-brief' }, label: 'View schedule', target: 'daily-brief', icon: 'svg[data-tool-icon="schedule"]' },
      { cli: 'dsh', toolName: 'present', args: { paths: ['/tmp/report.pdf'] }, label: 'Present files', target: 'report.pdf', icon: 'svg[data-tool-icon="artifacts"]' },
      { cli: 'dsh', toolName: 'list_subagent_models', args: { provider: 'deepseek' }, label: 'Subagent models', target: 'deepseek', icon: 'svg[data-tool-icon="agent"]' },
      { cli: 'Pi', toolName: 'find', args: { pattern: '*.rs', path: 'src-tauri' }, label: 'Glob', target: '*.rs · src-tauri', icon: 'svg[data-tool-icon="glob"]' },
    ])('adapts $cli tool $toolName -> $label', ({ toolName, args, label, target, icon }) => {
      const frame = { sessionUpdate: 'tool_call', title: toolName, kind: 'other', rawInput: args }
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName,
            source: 'external_cli',
            arguments: frame,
            structured_content: frame,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      if (target) expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
    })

    it('treats Kimi ReadMediaFile on an image as an image read thumbnail row', () => {
      render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: 'ReadMediaFile',
            source: 'external_cli',
            arguments: { path: '/tmp/diagram.png' },
          })}
        />,
      )
      expect(screen.getByRole('button', { name: /Viewed 1 image/ })).toBeVisible()
    })

    it.each([
      { provider: 'Tavily', brand: 'tavily', src: '/search-icons/tavily.png' },
      { provider: 'Exa', brand: 'exa', src: '/search-icons/exa.png' },
      { provider: 'Exa MCP', brand: 'exa', src: '/search-icons/exa.png' },
      { provider: 'Brave', brand: 'brave', src: '/search-icons/brave.svg' },
      { provider: 'Serper', brand: 'serper', src: '/search-icons/serper.png' },
      { provider: 'Bocha', brand: 'bocha', src: '/search-icons/bocha.png' },
      { provider: 'Zhipu', brand: 'zhipu', src: '/search-icons/zhipu.png' },
      { provider: 'Kimi', brand: 'kimi', src: '/search-icons/kimi.svg' },
      { provider: 'DeepSeek', brand: 'deepseek', src: '/search-icons/deepseek.svg' },
      { provider: 'Grok', brand: 'grok', src: '/search-icons/grok.png' },
      { provider: 'TinyFish', brand: 'tinyfish', src: '/search-icons/tinyfish.png' },
      { provider: 'TinyFish MCP', brand: 'tinyfish', src: '/search-icons/tinyfish.png' },
      { provider: 'Ollama', brand: 'ollama', src: '/search-icons/ollama.png' },
      { provider: 'SearXNG', brand: 'searxng', src: '/search-icons/searxng.svg' },
      { provider: 'Sofya', brand: 'sofya', src: '/search-icons/sofya.svg' },
      { provider: 'SpecStream', brand: 'specstream', src: '/search-icons/specstream.svg' },
    ] as const)('uses the official search-icons asset for Kivio web_search provider $provider', ({ provider, brand, src }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: 'web_search',
            source: 'native',
            structured_content: { provider },
          })}
        />,
      )
      const img = container.querySelector(`img[data-tool-icon="${brand}-brand"]`)
      expect(img).toBeVisible()
      expect(img).toHaveAttribute('src', src)
    })

    it.each([
      { toolName: 'web_search', source: 'native', structured_content: { provider: 'Keenable' }, brand: 'keenable' },
      { toolName: 'web_search', source: 'native', structured_content: { provider: 'OpenAI' }, brand: 'openai' },
      { toolName: 'mcp__notion__searchPages', source: 'mcp', brand: 'notion' },
      { toolName: 'mcp__github__create_pull_request', source: 'external_cli', brand: 'github' },
      { toolName: 'mcp__figma__get_design_context', source: 'external_cli', brand: 'figma' },
      { toolName: 'mcp__linear__list_issues', source: 'external_cli', brand: 'linear' },
      { toolName: 'mcp__slack__post_message', source: 'external_cli', brand: 'slack' },
      { toolName: 'mcp__chrome-devtools__take_screenshot', source: 'external_cli', brand: 'chrome' },
      { toolName: 'mcp__cloudflare__deploy_worker', source: 'external_cli', brand: 'cloudflare' },
      { toolName: 'mcp__vercel__list_deployments', source: 'external_cli', brand: 'vercel' },
      { toolName: 'mcp__gdocs__read_doc', source: 'external_cli', brand: 'google' },
    ] as const)('uses the $brand vector brand icon for $toolName', ({ toolName, source, brand, ...rest }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName,
            source,
            ...rest,
          })}
        />,
      )
      expect(container.querySelector(`svg[data-tool-icon="${brand}-brand"]`)).toBeVisible()
    })

    it.each([
      { toolName: 'bash_output', args: { job_id: 'bg-dev-server' }, label: 'Command output', target: 'bg-dev-server', icon: 'svg[data-tool-icon="terminal"]' },
      { toolName: 'kill_background', args: { job_id: 'bg-dev-server' }, label: 'Stop command', target: 'bg-dev-server', icon: 'svg[data-tool-icon="stop"]' },
      { toolName: 'save_plan', args: { title: 'Refactor auth flow' }, label: 'Save plan', target: 'Refactor auth flow', icon: 'svg[data-tool-icon="plan"]' },
      { toolName: 'save_assistant', args: { name: 'SQL Reviewer' }, label: 'Save assistant', target: 'SQL Reviewer', icon: 'svg[data-tool-icon="save"]' },
      { toolName: 'kivio_inspect', args: { topic: 'mcp' }, label: 'Inspect Kivio', target: 'mcp', icon: 'svg[data-tool-icon="lens"]' },
      { toolName: 'kivio_configure', args: { action: 'mcp_upsert', id: 'github', token: 'secret-should-not-show' }, label: 'Configure Kivio', target: 'mcp upsert · github', icon: 'svg[data-tool-icon="configure"]' },
      { toolName: 'initialize_goal_criteria', args: { criteria: [{ text: 'Tests pass' }, { text: 'UI verified' }] }, label: 'Set goal criteria', target: '2 criteria', icon: 'svg[data-tool-icon="goal"]' },
      { toolName: 'report_goal_progress', args: { summary: 'Unit tests green' }, label: 'Report goal progress', target: 'Unit tests green', icon: 'svg[data-tool-icon="goal"]' },
      { toolName: 'goal_complete', args: { summary: 'All acceptance criteria verified' }, label: 'Complete goal', target: 'All acceptance criteria verified', icon: 'svg[data-tool-icon="goal"]' },
      { toolName: 'goal_blocked', args: { reason: 'Missing staging credentials' }, label: 'Goal blocked', target: 'Missing staging credentials', icon: 'svg[data-tool-icon="goal"]' },
      { toolName: 'goal_wait', args: { reason: 'Waiting for PR approval' }, label: 'Wait on goal', target: 'Waiting for PR approval', icon: 'svg[data-tool-icon="goal"]' },
    ])('renders readable labels and targets for Kivio native tool $toolName', ({ toolName, args, label, target, icon }) => {
      const { container } = render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName,
            source: 'native',
            arguments: args,
          })}
        />,
      )
      expect(screen.getByText(label, { exact: true })).toBeVisible()
      expect(screen.getByText(target)).toBeVisible()
      expect(container.querySelector(icon)).toBeVisible()
      expect(container).not.toHaveTextContent('secret-should-not-show')
    })

    it('adapts Antigravity native run_command CI output, spinner cleanup, and truncated log links', async () => {
      const user = userEvent.setup()
      const openedPaths: string[] = []
      const unlisten = onDockPreviewRequest((path) => {
        openedPaths.push(path)
        return true
      })
      try {
        const frame = {
          sessionUpdate: 'tool_call',
          name: 'run_command',
          kind: 'execute',
          title: 'gh run view 48740289610 --json jobs',
          rawInput: {
            CommandLine: 'gh run view 48740289610 --json jobs',
            WaitMsBeforeAsync: 5000,
            NotificationTimeoutSeconds: 60,
            toolSummary: 'Check CI run 48740289610 jobs status',
          },
          rawOutput: { exit_code: 0 },
        }
        const preview = [
          "The tool's output was truncated due to being too long. You can find the full output in a file at file:///Users/zmair/.gemini/antigravity-cli/brain/demo/.system_generated/steps/304/output.txt.",
          '',
          'Here is a preview with the middle of the output truncated:',
          'Duration: 19s',
          'Command exited with code 0.',
          '',
          'Command output:',
          '\r\r⣾\r\r⣽\r\r⣻\r149830584227 browser-tests: completed/success',
          '149830584502 Rust (windows-latest): completed / failure | Run cargo test',
        ].join('\n')
        const { container } = render(
          <LangContext.Provider value="zh">
            <ToolCallBlock
              defaultOpen
              toolCall={buildToolCall({
                toolName: frame.title,
                source: 'external_cli',
                status: 'success',
                arguments: frame,
                structured_content: frame,
                result_preview: preview,
              })}
            />
          </LangContext.Provider>,
        )
        expect(screen.getByText('Check CI run 48740289610 jobs status')).toBeVisible()
        expect(container).not.toHaveTextContent('WaitMsBeforeAsync')
        expect(container).not.toHaveTextContent('NotificationTimeoutSeconds')
        expect(container).not.toHaveTextContent('⣾')
        expect(screen.getByText('退出码 0')).toBeVisible()
        expect(screen.getByText('19s')).toBeVisible()
        expect(screen.getByText('输出已截断')).toBeVisible()
        expect(screen.getByText('browser-tests')).toBeVisible()
        expect(screen.getByText('Rust (windows-latest)')).toBeVisible()
        expect(screen.getByText('Run cargo test')).toBeVisible()
        const pre = container.querySelector('pre.custom-scrollbar')
        expect(pre?.textContent).toContain('149830584227 browser-tests: completed/success')
        await user.click(screen.getByRole('button', { name: '查看完整输出' }))
        expect(openedPaths).toEqual([
          '/Users/zmair/.gemini/antigravity-cli/brain/demo/.system_generated/steps/304/output.txt',
        ])
      } finally {
        unlisten()
      }
    })

    it('adapts Antigravity background task command output and compact manage_task IDs', async () => {
      const user = userEvent.setup()
      const openedPaths: string[] = []
      const unlisten = onDockPreviewRequest((path) => {
        openedPaths.push(path)
        return true
      })
      try {
        const bgFrame = {
          sessionUpdate: 'tool_call',
          name: 'run_command',
          kind: 'execute',
          title: 'gh run watch 48740289610 --exit-status --compact',
          rawInput: {
            CommandLine: 'gh run watch 48740289610 --exit-status --compact',
            WaitMsBeforeAsync: 5000,
            toolSummary: 'Watch main CI run 48740289610',
          },
        }
        const bgPreview = [
          'Created At: 2026-12-11T15:55:22+08:00',
          'Tool is running as a background task with task id: 613bd736-f29f-4198-8b63-b8e31af2aa8d/task-400',
          'Task Description: gh run watch 48740289610 --exit-status --compact',
          'Task logs are available at: file:///Users/zmair/.gemini/antigravity-cli/brain/613bd736-f29f-4198-8b63-b8e31af2aa8d/.system_generated/tasks/task-400.log',
          'Log output:',
          'Watching CI run 48740289610',
        ].join('\n')
        const { unmount } = render(
          <LangContext.Provider value="zh">
            <ToolCallBlock
              defaultOpen
              toolCall={buildToolCall({
                toolName: bgFrame.title,
                source: 'external_cli',
                status: 'success',
                arguments: bgFrame,
                structured_content: bgFrame,
                result_preview: bgPreview,
              })}
            />
          </LangContext.Provider>,
        )
        expect(screen.getByText('后台任务 · task-400')).toBeVisible()
        expect(screen.getByText('Watching CI run 48740289610')).toBeVisible()
        await user.click(screen.getByRole('button', { name: '查看任务日志' }))
        expect(openedPaths).toEqual([
          '/Users/zmair/.gemini/antigravity-cli/brain/613bd736-f29f-4198-8b63-b8e31af2aa8d/.system_generated/tasks/task-400.log',
        ])
        unmount()

        const manageFrame = {
          sessionUpdate: 'tool_call',
          title: 'Run manage_task',
          kind: 'other',
          rawInput: {
            Action: 'status',
            TaskId: '613bd736-f29f-4198-8b63-b8e31af2aa8d/task-400',
          },
        }
        render(
          <ToolCallBlock
            toolCall={buildToolCall({
              toolName: 'Run manage_task',
              source: 'external_cli',
              arguments: manageFrame,
              structured_content: manageFrame,
            })}
          />,
        )
        expect(screen.getByText('status · task-400')).toBeVisible()
      } finally {
        unlisten()
      }
    })

    it('adapts Antigravity Swarm tools and command cwd, imagePath, and tail-truncated output', async () => {
      const user = userEvent.setup()
      const openedPaths: string[] = []
      const unlisten = onDockPreviewRequest((path) => {
        openedPaths.push(path)
        return true
      })
      try {
        const swarmCases = [
          {
            title: 'Run swarm',
            rawInput: { action: 'add', name: 'reviewer', tasks: ['a', 'b'], model: 'gemini-4-neon' },
            label: 'Add swarm worker',
            target: '@reviewer-1..2 · gemini-4-neon',
          },
          {
            title: 'Run post_message',
            rawInput: { channel: '#ci', message: 'All Rust tests green' },
            label: 'Post to swarm board',
            target: '#ci · All Rust tests green',
          },
          {
            title: 'Run read_board',
            rawInput: { status: true },
            label: 'Read swarm board',
            target: 'status',
          },
          {
            title: 'Run swarm_wait',
            rawInput: { channel: '#ci' },
            label: 'Wait for swarm board',
            target: '#ci',
          },
        ]
        for (const item of swarmCases) {
          const frame = { sessionUpdate: 'tool_call', title: item.title, kind: 'other', rawInput: item.rawInput }
          const { unmount } = render(
            <ToolCallBlock
              toolCall={buildToolCall({
                toolName: item.title,
                source: 'external_cli',
                arguments: frame,
                structured_content: frame,
              })}
            />,
          )
          expect(screen.getByText(item.label, { exact: true })).toBeVisible()
          expect(screen.getByText(item.target)).toBeVisible()
          unmount()
        }

        const cmdFrame = {
          sessionUpdate: 'tool_call',
          name: 'run_command',
          kind: 'execute',
          title: 'cargo test',
          rawInput: {
            CommandLine: 'cargo test',
            WorkingDirectory: '/repo/src-tauri',
            toolSummary: 'Run Rust suite',
          },
          rawOutput: {
            exit_code: 1,
            imagePath: '/tmp/screenshot.png',
          },
        }
        render(
          <LangContext.Provider value="zh">
            <ToolCallBlock
              defaultOpen
              toolCall={buildToolCall({
                toolName: cmdFrame.title,
                source: 'external_cli',
                status: 'error',
                arguments: cmdFrame,
                structured_content: cmdFrame,
                result_preview: 'Duration: 12s\nCommand exited with code 1.\n\nCommand output:\n[Earlier output truncated]\nFAILED test_auth',
              })}
            />
          </LangContext.Provider>,
        )
        expect(screen.getByText('/repo/src-tauri')).toBeVisible()
        expect(screen.getByText('已省略前段输出')).toBeVisible()
        expect(screen.getByText('FAILED test_auth')).toBeVisible()
        await user.click(screen.getByRole('button', { name: '查看输出图片' }))
        expect(openedPaths).toEqual(['/tmp/screenshot.png'])
      } finally {
        unlisten()
      }
    })

    it('does not misclassify Markdown bullet lists in gh pr view as pending CI checks', () => {
      const prFrame = {
        sessionUpdate: 'tool_call',
        name: 'run_command',
        kind: 'execute',
        title: 'gh pr view 42',
        rawInput: {
          CommandLine: 'gh pr view 42',
          toolSummary: 'Inspect PR 42',
        },
        rawOutput: { exit_code: 0 },
      }
      render(
        <LangContext.Provider value="zh">
          <ToolCallBlock
            defaultOpen
            toolCall={buildToolCall({
              toolName: prFrame.title,
              source: 'external_cli',
              status: 'success',
              arguments: prFrame,
              structured_content: prFrame,
              result_preview: [
                'Command exited with code 0.',
                '',
                'Command output:',
                'title:\tFix login crash',
                '* Fix login crash on empty token',
                '* Update unit tests',
              ].join('\n'),
            })}
          />
        </LangContext.Provider>,
      )
      expect(screen.queryByText(/项待完成/)).not.toBeInTheDocument()
      expect(screen.getByText(/Fix login crash on empty token/)).toBeVisible()
    })

    it('renders Codex/Pi/OpenCode command exit codes, ANSI-cleaned streaming, unified diffs, and OpenCode read XML cleanly', () => {
      // 1. Codex/Pi command with structured exitCode renders monospace output & exit badge
      const { unmount: unmountCmd } = render(
        <LangContext.Provider value="zh">
          <ToolCallBlock
            defaultOpen
            toolCall={buildToolCall({
              toolName: 'Bash',
              source: 'external_cli',
              status: 'error',
              arguments: {
                command: 'cargo test',
                commandActions: [{ type: 'unknown', command: 'cargo test' }, { type: 'unknown', command: 'echo done' }],
              },
              structured_content: { exitCode: 101 },
              result_preview: 'running 2 tests\ntest auth ... FAILED\nfailures:\n    auth',
            })}
          />
        </LangContext.Provider>,
      )
      expect(screen.getByText('退出码 101')).toBeVisible()
      expect(screen.getByText(/test auth \.\.\. FAILED/)).toBeVisible()
      expect(screen.queryByText(/commandActions/)).not.toBeInTheDocument()
      unmountCmd()

      // 2. StreamingToolOutput strips raw ANSI and CR redraw noise
      const { unmount: unmountStream } = render(
        <ToolCallBlock
          defaultOpen
          toolCall={buildToolCall({
            toolName: 'Bash',
            source: 'external_cli',
            status: 'running',
            arguments: { command: 'npm run build' },
            result_preview: '\u001b[32mBuilding\u001b[0m\rDone compiling',
          })}
        />,
      )
      expect(screen.getByText('Done compiling')).toBeVisible()
      unmountStream()

      // 3. Pi edit (oldText/newText + structured diff) & OpenCode edit (oldString/newString) render +N -N
      const { unmount: unmountPiEdit } = render(
        <ToolCallBlock
          defaultOpen
          toolCall={buildToolCall({
            toolName: 'edit',
            source: 'external_cli',
            status: 'completed',
            arguments: { path: '@src/main.ts', edits: [{ oldText: 'old()', newText: 'newA()\nnewB()' }] },
            structured_content: { diff: '--- a/src/main.ts\n+++ b/src/main.ts\n@@ -1 +1,2 @@\n-old()\n+newA()\n+newB()' },
          })}
        />,
      )
      expect(screen.getAllByText('+2')[0]).toBeVisible()
      expect(screen.getAllByText('-1')[0]).toBeVisible()
      unmountPiEdit()

      // 4. OpenCode read XML envelope unwraps cleanly & recognizes directory reads
      const { unmount: unmountOcRead } = render(
        <ToolCallBlock
          defaultOpen
          toolCall={buildToolCall({
            toolName: 'read',
            source: 'external_cli',
            status: 'completed',
            arguments: { filePath: '/repo/src/index.ts' },
            result_preview: '<path>/repo/src/index.ts</path>\n<type>file</type>\n<content>export const x = 1\nexport const y = 2</content>\n(End of file)',
          })}
        />,
      )
      expect(screen.queryByText(/<path>/)).not.toBeInTheDocument()
      expect(screen.getByText(/export const x = 1/)).toBeVisible()
      expect(screen.getByText(/\(End of file\)/)).toBeVisible()
      unmountOcRead()

      // 5. Claude SendMessage with recipient/summary renders Send message target
      render(
        <ToolCallBlock
          toolCall={buildToolCall({
            toolName: 'SendMessage',
            source: 'external_cli',
            status: 'completed',
            arguments: { to: 'reviewer', summary: 'Check auth diff' },
          })}
        />,
      )
      expect(screen.getByText('Send message')).toBeVisible()
      expect(screen.getByText(/reviewer · Check auth diff/)).toBeVisible()
    })

    it('keeps Claude Write/failed Edit arg-diff fallback and unwraps truncated OpenCode read XML cleanly', () => {
      // 1. Failed Claude Edit whose structured_content is only raw ToolUse input `{ file_path }`
      //    must NOT be treated as an applied structuredFileMutation.
      const { unmount: unmountFailed } = render(
        <LangContext.Provider value="zh">
          <ToolCallBlock
            defaultOpen
            toolCall={buildToolCall({
              toolName: 'Edit',
              source: 'external_cli',
              status: 'error',
              arguments: { file_path: '/repo/src/a.ts', old_string: 'old()', new_string: 'new()' },
              structured_content: { file_path: '/repo/src/a.ts', old_string: 'old()', new_string: 'new()' },
              error: 'old_string not found',
            })}
          />
        </LangContext.Provider>,
      )
      expect(screen.queryByText(/已应用/)).not.toBeInTheDocument()
      expect(screen.getByText(/old_string not found/)).toBeVisible()
      unmountFailed()

      // 2. Truncated OpenCode read XML (closing </content> cut off at 800 chars) still strips XML tags
      const { unmount: unmountTrunc } = render(
        <ToolCallBlock
          defaultOpen
          toolCall={buildToolCall({
            toolName: 'read',
            source: 'external_cli',
            status: 'completed',
            arguments: { filePath: '/repo/src/big.ts', offset: 10 },
            result_preview: '<path>/repo/src/big.ts</path>\n<type>file</type>\n<content>const a = 1\nconst b = 2…',
          })}
        />,
      )
      expect(screen.queryByText(/<path>/)).not.toBeInTheDocument()
      expect(screen.getByText(/10\s+const a = 1/)).toBeVisible()
      unmountTrunc()

      // 3. Multi-file ACP diffBlocks render separate files cleanly
      render(
        <ToolCallBlock
          defaultOpen
          toolCall={buildToolCall({
            toolName: 'edit_file',
            source: 'external_cli',
            status: 'completed',
            structured_content: {
              sessionUpdate: 'tool_call_update',
              kind: 'edit',
              diffBlocks: [
                { type: 'diff', path: 'src/a.ts', oldText: 'a1', newText: 'a2' },
                { type: 'diff', path: 'src/b.ts', oldText: 'b1', newText: 'b2\nb3' },
              ],
            },
          })}
        />,
      )
      expect(screen.getAllByText('+3')[0]).toBeVisible()
      expect(screen.getAllByText('-2')[0]).toBeVisible()
    })
  })
})
