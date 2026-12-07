import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { AskUserBlock } from './AskUserBlock'
import { AsyncQuestionsContext } from './asyncQuestionsContext'
import { userPromptEventToRecord } from './streamApply'
import { api } from '../api/tauri'
import { createAskUserDraftStorage } from './askUserTools'
import mcpContract from './fixtures/ask-user-mcp-contract.json'
import type { ToolCallRecord } from './types'

/** 待答的问用户卡片。`variant="docked"` 是吊在输入框上方的那张（用户在这里作答）；
 *  消息流里的 inline 变体只剩一行痕迹，那条契约在 ToolCallBlock.test 里。 */
function askUserCall(askUser: Record<string, unknown>): ToolCallRecord {
  return {
    id: 'tool-1',
    toolCallId: 'tool-1',
    toolName: 'AskUserQuestion',
    source: 'external_cli',
    status: 'running',
    structured_content: { askUser },
  }
}

const RETRY_QUESTION = {
  id: '0',
  prompt: '用哪种方式重试？',
  options: [
    { id: '0', label: '指数退避', description: '首次 200ms，每次翻倍' },
    { id: '1', label: '立即重试' },
    { id: '2', label: '不重试' },
  ],
  allow_multiple: false,
  allow_custom: true,
}

it('only submits a bounded multiple choice after selecting a valid number of options', async () => {
  const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
  try {
    render(<AskUserBlock variant="docked" interactionId="bounded" toolCall={askUserCall({
      phase: 'awaiting', questions: [{ ...RETRY_QUESTION, required: false, allow_custom: false, allow_multiple: true,
        value_schema: { type: 'array', minItems: 2, maxItems: 2 } }],
    })} />)
    const send = screen.getByRole('button', { name: '提交' })
    const options = screen.getAllByRole('option')
    expect(send).toBeEnabled()
    fireEvent.click(options[0])
    expect(send).toBeDisabled()
    fireEvent.click(options[1])
    expect(send).toBeEnabled()
    fireEvent.click(options[2])
    expect(send).toBeDisabled()
    fireEvent.click(options[0])
    fireEvent.click(send)
    await waitFor(() => expect(submit).toHaveBeenCalledWith('bounded', {
      '0': { selected_option_ids: ['1', '2'], custom_text: null },
    }, false))
  } finally {
    submit.mockRestore()
  }
})

describe('AskUserBlock', () => {
  afterEach(() => vi.restoreAllMocks())
  it('masks a private Codex answer and submits it without copying it into a shared draft', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    const storage = createAskUserDraftStorage()
    const { container } = render(<AskUserBlock variant="docked" interactionId="interaction-1" draftStorage={storage}
      toolCall={askUserCall({ phase: 'awaiting', questions: [{
        id: 'pin', prompt: 'Private code', options: [], allowCustom: true, isSecret: true,
      }] })} />)
    const field = container.querySelector('input')!
    expect(field).toHaveAttribute('type', 'password')
    fireEvent.change(field, { target: { value: '  sample  code  ' } })
    expect(JSON.stringify(storage.read())).not.toContain('sample')
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      pin: { selected_option_ids: [], custom_text: '  sample  code  ' },
    }, false))
  })
  it('locks the submitted draft until a failed answer can be retried', async () => {
    let rejectSubmission: (error: Error) => void = () => {}
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockImplementationOnce(() => new Promise((_, reject) => {
      rejectSubmission = reject
    })).mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
    })} />)
    const [first, second] = screen.getAllByRole('option')
    act(() => {
      fireEvent.click(first)
      fireEvent.click(second)
    })
    expect(submit).toHaveBeenCalledOnce()
    expect(first).toHaveAttribute('aria-selected', 'true')
    expect(second).toHaveAttribute('aria-selected', 'false')
    expect(second).toBeDisabled()
    expect(screen.getByPlaceholderText('自己写一个…')).toBeDisabled()
    await act(async () => { rejectSubmission(new Error('请重试')) })
    expect(second).toBeEnabled()
    expect(screen.getByPlaceholderText('自己写一个…')).toBeEnabled()
    fireEvent.click(second)
    await waitFor(() => expect(submit).toHaveBeenLastCalledWith('interaction-1', {
      '0': { selected_option_ids: ['1'], custom_text: null },
    }, false))
  })

  it('starts each question at the top of its scrollable options', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', answers: {},
      questions: [RETRY_QUESTION, { ...RETRY_QUESTION, id: '1', prompt: '下一题' }],
    })} />)
    screen.getByRole('listbox').scrollTop = 160
    fireEvent.click(screen.getAllByRole('option')[0])
    expect(screen.getByRole('listbox', { name: '下一题' }).scrollTop).toBe(0)
  })

  it('keeps the keyboard-highlighted option inside the options viewport', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
    })} />)
    const list = screen.getByRole('listbox')
    vi.spyOn(list, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 0, 200, 100))
    screen.getAllByRole('option').forEach((option, index) => {
      vi.spyOn(option, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, index * 40, 200, 40))
    })
    fireEvent.keyDown(list, { key: 'ArrowDown' })
    fireEvent.keyDown(list, { key: 'ArrowDown' })
    expect(list.scrollTop).toBe(20)
  })

  it('submits an unchanged camelCase prefill from the user prompt event verbatim', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    const toolCall = userPromptEventToRecord({
      conversationId: 'conversation-1', runId: 'run-1', interactionId: 'interaction-1', toolCallId: 'tool-1',
      name: 'PiExtensionInput', source: 'external_cli',
      prompt: { questions: [{
        id: '0', prompt: 'Branch', options: [], allowCustom: true, defaultValue: '  feature/pi  ',
      }] },
    })
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={toolCall} />)
    expect(screen.getByPlaceholderText('自己写一个…')).toHaveValue('  feature/pi  ')
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: [], custom_text: '  feature/pi  ' },
    }, false))
  })

  it('preserves multiline Pi editor prefill and lets Enter insert a line instead of submitting', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    const toolCall = { ...askUserCall({
      phase: 'awaiting', questions: [{
        id: '0', prompt: 'Commit message', options: [], allow_custom: true,
        default_value: '  subject\n\nbody\n', valueSchema: { type: 'string' },
      }], answers: {},
    }), toolName: 'PiExtensionEditor' }
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={toolCall} />)
    const input = screen.getByPlaceholderText('自己写一个…')
    expect(input.tagName).toBe('TEXTAREA')
    expect(input).toHaveValue('  subject\n\nbody\n')
    fireEvent.keyDown(input, { key: 'Enter' })
    expect(submit).not.toHaveBeenCalled()
    fireEvent.keyDown(input, { key: 'Enter', ctrlKey: true })
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: [], custom_text: '  subject\n\nbody\n' },
    }, false))
  })

  it('keeps a cleared user edit when the same prompt is updated', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    const question = {
      id: '0', prompt: 'Message', options: [], allowCustom: true,
      valueSchema: { type: 'string' }, defaultValue: 'initial',
    }
    const { rerender } = render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [question], answers: {},
    })} />)
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '' } })
    rerender(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [{ ...question, defaultValue: 'updated' }], answers: {},
    })} />)
    expect(screen.getByPlaceholderText('自己写一个…')).toHaveValue('')
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: [], custom_text: '' },
    }, false))
  })

  it('allows submitting an unchanged empty editor prefill', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={{ ...askUserCall({
      phase: 'awaiting', questions: [{
        id: '0', prompt: 'Message', options: [], allowCustom: true,
        valueSchema: { type: 'string' }, defaultValue: '',
      }], answers: {},
    }), toolName: 'PiExtensionEditor' }} />)
    expect(screen.getByText('提交')).toBeEnabled()
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: [], custom_text: '' },
    }, false))
  })

  it('replaces a prefilled custom answer when the user picks a single option', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [{
        ...RETRY_QUESTION, valueSchema: { type: 'string' }, defaultValue: 'custom',
      }], answers: {},
    })} />)
    fireEvent.click(screen.getByRole('option', { name: /立即重试/ }))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: ['1'], custom_text: null },
    }, false))
  })

  it('round-trips the Rust MCP contract fixture through the form without losing optional or typed values', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: mcpContract.expectedQuestions, answers: {},
    })} />)
    fireEvent.click(screen.getByRole('option', { name: /否/ }))
    expect(screen.getByText('environment')).toBeInTheDocument()
    expect(screen.getByText('提交')).toBeDisabled()
    fireEvent.click(screen.getByLabelText('下一题'))
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: 'draft' } })
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '' } })
    fireEvent.click(screen.getByLabelText('下一题'))
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '0' } })
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', mcpContract.answers, false))
  })

  it('renders a schema enum with only one legal choice', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [{
        id: 'mode', prompt: '工作模式', options: [{ id: '0', label: '只读' }], required: true,
        valueSchema: { type: 'string', enum: ['readonly'] },
      }], answers: {},
    })} />)
    fireEvent.click(screen.getByRole('option', { name: /只读/ }))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      mode: { selected_option_ids: ['0'], custom_text: null },
    }, false))
  })

  it('preserves a rejected draft for correction and submits zero and false without treating them as missing', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice')
      .mockRejectedValueOnce(new Error('count: expected a finite number'))
      .mockResolvedValue(undefined)
    const resolved = vi.fn()
    const payload = {
      phase: 'awaiting', questions: [
        { id: 'count', prompt: '数量', options: [], allow_custom: true, required: true, valueSchema: { type: 'number' } },
        { id: 'enabled', prompt: '是否启用', required: true, options: [{ id: 'true', label: '是' }, { id: 'false', label: '否' }], valueSchema: { type: 'boolean' } },
      ], answers: {},
    }
    const { rerender } = render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall(payload)} onResolved={resolved} />)
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: 'invalid' } })
    fireEvent.click(screen.getByLabelText('下一题'))
    fireEvent.click(screen.getByText('否'))
    fireEvent.click(screen.getByText('提交'))
    await screen.findByText('count: expected a finite number')
    expect(resolved).not.toHaveBeenCalled()
    rerender(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({ ...payload })} onResolved={resolved} />)
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-selected', 'true')
    fireEvent.click(screen.getByLabelText('上一题'))
    expect(screen.getByPlaceholderText('自己写一个…')).toHaveValue('invalid')
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '0' } })
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenLastCalledWith('interaction-1', {
      count: { selected_option_ids: [], custom_text: '0' },
      enabled: { selected_option_ids: ['false'], custom_text: null },
    }, false))
    expect(resolved).toHaveBeenCalledOnce()
  })

  it('keeps historical questions without required mandatory', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION, { ...RETRY_QUESTION, id: 'next' }], answers: {},
    })} />)
    expect(screen.getByLabelText('下一题')).toBeDisabled()
    expect(screen.getByText('提交')).toBeDisabled()
  })

  it('sends only one response when an answer and cancellation arrive in the same render batch', async () => {
    let finish: (() => void) | undefined
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockImplementation(() => new Promise<void>((resolve) => { finish = resolve }))
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
    })} />)
    act(() => {
      fireEvent.click(screen.getAllByRole('option')[0])
      fireEvent.click(screen.getByLabelText('跳过这次询问'))
    })
    const responseCount = submit.mock.calls.length
    await act(async () => finish?.())
    expect(responseCount).toBe(1)
  })

  it('distinguishes an explicitly edited empty string from an omitted optional string', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [{
        id: 'note', prompt: '补充说明', options: [], allow_custom: true, required: false,
        value_schema: { type: 'string' },
      }], answers: {},
    })} />)
    const input = screen.getByPlaceholderText('自己写一个…')
    fireEvent.change(input, { target: { value: 'draft' } })
    fireEvent.change(input, { target: { value: '' } })
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      note: { selected_option_ids: [], custom_text: '' },
    }, false))
    submit.mockRestore()
  })

  it('explicitly accepts an all-optional form with an empty object without applying schema defaults', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [{
        id: 'note', prompt: '补充说明', options: [], allow_custom: true, required: false,
        valueSchema: { type: 'string', default: '自动填入' },
      }],
      answers: {},
    })} />)
    expect(screen.getByPlaceholderText('自己写一个…')).toHaveValue('')
    expect(submit).not.toHaveBeenCalled()
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {}, false))
    submit.mockRestore()
  })

  it('allows skipping an optional middle question and omits it from the submitted answers', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [
        RETRY_QUESTION,
        { id: 'note', prompt: '补充说明', options: [], allow_custom: true, required: false },
        { id: 'last', prompt: '确认方案', options: RETRY_QUESTION.options },
      ],
      answers: {},
    })} />)
    fireEvent.click(screen.getAllByRole('option')[0])
    expect(screen.getByLabelText('下一题')).toBeEnabled()
    expect(screen.getByText('提交')).toBeDisabled()
    fireEvent.click(screen.getByLabelText('下一题'))
    fireEvent.click(screen.getAllByRole('option')[1])
    fireEvent.click(screen.getByText('提交'))
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '0': { selected_option_ids: ['0'], custom_text: null },
      last: { selected_option_ids: ['1'], custom_text: null },
    }, false))
    submit.mockRestore()
  })

  it('answers asynchronous inline cards through ordinary messages without stealing focus', async () => {
    const reply = vi.fn().mockResolvedValue(undefined)
    render(<AsyncQuestionsContext.Provider value={{ closedIds: new Set(), reply }}>
      <input aria-label="composer" autoFocus />
      <AskUserBlock toolCall={askUserCall({
        async: true, phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
      })} />
    </AsyncQuestionsContext.Provider>)
    expect(screen.getByLabelText('composer')).toHaveFocus()
    fireEvent.click(screen.getAllByRole('option')[1])
    await waitFor(() => expect(reply).toHaveBeenCalledWith('tool-1', '用哪种方式重试？\n立即重试'))
  })

  it('preserves native Codex question indexes after blank questions are filtered', async () => {
    const reply = vi.fn().mockResolvedValue(undefined)
    const call = {
      ...askUserCall({
        async: true, phase: 'awaiting',
        questions: [
          { id: '0', prompt: ' ', options: [], allow_custom: true },
          { id: '1', prompt: '使用哪个环境？', options: [], allow_custom: true },
        ],
        answers: {},
      }),
      id: 'codex-async-item-42',
      toolCallId: 'codex-async-item-42',
    }
    render(<AsyncQuestionsContext.Provider value={{ closedIds: new Set(), reply }}>
      <AskUserBlock toolCall={call} />
    </AsyncQuestionsContext.Provider>)
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: 'staging' } })
    fireEvent.keyDown(screen.getByPlaceholderText('自己写一个…'), { key: 'Enter' })
    await waitFor(() => expect(reply).toHaveBeenCalledOnce())
    const [id, text] = reply.mock.calls[0] as [string, string]
    expect(id).toBe('codex-async-item-42')
    const answers = JSON.parse(text.slice('<send_user_message_question_reply>'.length, -'</send_user_message_question_reply>'.length))
    expect(answers).toEqual([{
      questionItemId: JSON.stringify(['request_user_input_async', 'item-42', 1]),
      question: '使用哪个环境？',
      answer: 'staging',
    }])
  })

  it('supports free text and skipping async questions, and closes superseded cards', async () => {
    const reply = vi.fn().mockResolvedValue(undefined)
    const call = askUserCall({ async: true, phase: 'awaiting', questions: [{
      id: '0', prompt: '还有补充吗？', options: [], allow_custom: true,
    }], answers: {} })
    const { rerender } = render(<AsyncQuestionsContext.Provider value={{ closedIds: new Set(), reply }}>
      <AskUserBlock toolCall={call} />
    </AsyncQuestionsContext.Provider>)
    const input = screen.getByPlaceholderText('自己写一个…')
    fireEvent.change(input, { target: { value: '保留兼容性' } })
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(reply).toHaveBeenCalledWith('tool-1', '还有补充吗？\n保留兼容性'))
    fireEvent.click(screen.getByLabelText('跳过这次询问'))
    await waitFor(() => expect(reply).toHaveBeenCalledWith('tool-1', null))
    rerender(<AsyncQuestionsContext.Provider value={{ closedIds: new Set(['tool-1']), reply }}>
      <AskUserBlock toolCall={call} />
    </AsyncQuestionsContext.Provider>)
    expect(screen.queryByPlaceholderText('自己写一个…')).not.toBeInTheDocument()
    expect(screen.getByText('此问题已收起')).toBeInTheDocument()
  })

  it('renders the question as the title with numbered options', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [RETRY_QUESTION],
      answers: {},
    })} />)
    expect(screen.getByText('用哪种方式重试？')).toBeInTheDocument()
    expect(screen.getAllByRole('option')).toHaveLength(3)
    expect(screen.getByText('指数退避')).toBeInTheDocument()
    expect(screen.getByText('首次 200ms，每次翻倍')).toBeInTheDocument()
    // 单题：不出「1/1」也不出翻页键，一道题的进度条是纯噪声。
    expect(screen.queryByText('1/1')).not.toBeInTheDocument()
    expect(screen.queryByLabelText('上一题')).not.toBeInTheDocument()
    expect(screen.queryByLabelText('下一题')).not.toBeInTheDocument()
    // 单题单选点一下就是答案，不该再出现「提交」。
    expect(screen.queryByText('提交')).not.toBeInTheDocument()
  })

  it('shows the pager and a submit button only when there are several questions', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [
        RETRY_QUESTION,
        { id: '1', prompt: '要补测试吗？', options: [{ id: '0', label: '要' }, { id: '1', label: '不要' }], allow_multiple: false, allow_custom: false },
      ],
      answers: {},
    })} />)
    expect(screen.getByText('1/2')).toBeInTheDocument()
    expect(screen.getByLabelText('下一题')).toBeInTheDocument()
    expect(screen.getByText('提交')).toBeInTheDocument()
  })

  // 多选时同一批次连点两项：React 会把两次点击合成一次渲染，若从 state 里读草稿，
  // 第二下会拿着旧值把第一下覆盖掉（实测只剩后一项）。
  it('keeps both picks when two multi-select options are clicked in one batch', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [{
        id: '0',
        prompt: '哪些模块要一起改？',
        options: [{ id: '0', label: '运行时' }, { id: '1', label: '用量面板' }, { id: '2', label: '右侧栏' }],
        allow_multiple: true,
        allow_custom: false,
      }],
      answers: {},
    })} />)
    const options = screen.getAllByRole('option')
    // 包在同一个 act 里才是「一次渲染两次点击」—— 单独 fireEvent 会各自 flush，复现不出来。
    act(() => {
      fireEvent.click(options[1])
      fireEvent.click(options[2])
    })
    expect(screen.getAllByRole('option')[1]).toHaveAttribute('aria-selected', 'true')
    expect(screen.getAllByRole('option')[2]).toHaveAttribute('aria-selected', 'true')
  })

  it('renders a free-text question when there are no options', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting',
      questions: [{
        id: 'note',
        prompt: '还有补充吗？',
        options: [],
        allow_multiple: false,
        allow_custom: true,
      }],
      answers: {},
    })} />)
    expect(screen.getByText('还有补充吗？')).toBeInTheDocument()
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
    expect(screen.getByPlaceholderText('自己写一个…')).toBeInTheDocument()
  })

  it('custom input: IME composition Enter does not submit, digits are typed instead of picking an option', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
    })} />)
    const input = screen.getByPlaceholderText('自己写一个…')
    fireEvent.change(input, { target: { value: 'ni' } })
    fireEvent.keyDown(input, { key: 'Enter', isComposing: true, keyCode: 229 })
    fireEvent.keyDown(input, { key: '1' })
    expect(submit).not.toHaveBeenCalled()
    fireEvent.keyDown(input, { key: 'Enter' })
    await waitFor(() => expect(submit).toHaveBeenCalledWith(
      'interaction-1', { '0': { selected_option_ids: [], custom_text: 'ni' } }, false,
    ))
  })

  it('custom input: shows a visible submit button once text is typed on a single-select question', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [RETRY_QUESTION], answers: {},
    })} />)
    expect(screen.queryByText('提交')).not.toBeInTheDocument()
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '别的办法' } })
    expect(screen.getByText('提交')).toBeEnabled()
  })

  it('custom input: Enter on a multi-question card advances, and submits on the last one', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    const question = (id: string) => ({ ...RETRY_QUESTION, id, prompt: `题${id}` })
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [question('1'), question('2')], answers: {},
    })} />)
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '甲' } })
    fireEvent.keyDown(screen.getByPlaceholderText('自己写一个…'), { key: 'Enter' })
    expect(screen.getByText('题2')).toBeInTheDocument()
    expect(submit).not.toHaveBeenCalled()
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '乙' } })
    fireEvent.keyDown(screen.getByPlaceholderText('自己写一个…'), { key: 'Enter' })
    await waitFor(() => expect(submit).toHaveBeenCalledWith('interaction-1', {
      '1': { selected_option_ids: [], custom_text: '甲' },
      '2': { selected_option_ids: [], custom_text: '乙' },
    }, false))
  })

  it('single-select: option and custom text are mutually exclusive', async () => {
    const submit = vi.spyOn(api, 'chatSubmitUserChoice').mockResolvedValue(undefined)
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [{ ...RETRY_QUESTION, required: false }], answers: {},
    })} />)
    const input = screen.getByPlaceholderText('自己写一个…')
    fireEvent.change(input, { target: { value: '自己的想法' } })
    fireEvent.click(screen.getByRole('option', { name: /立即重试/ }))
    await waitFor(() => expect(submit).toHaveBeenCalledWith(
      'interaction-1', { '0': { selected_option_ids: ['1'], custom_text: null } }, false,
    ))
  })

  it('multi-question: focus returns to the list after Enter in the custom input advances', () => {
    const question = (id: string) => ({ ...RETRY_QUESTION, id, prompt: `题${id}` })
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'awaiting', questions: [question('1'), question('2')], answers: {},
    })} />)
    fireEvent.change(screen.getByPlaceholderText('自己写一个…'), { target: { value: '甲' } })
    fireEvent.keyDown(screen.getByPlaceholderText('自己写一个…'), { key: 'Enter' })
    expect(screen.getByRole('listbox')).toHaveFocus()
  })

  it('renders answers read-only once the phase is answered', () => {
    render(<AskUserBlock variant="docked" interactionId="interaction-1" toolCall={askUserCall({
      phase: 'answered',
      questions: [RETRY_QUESTION],
      answers: { '0': { selected_option_ids: ['1'], custom_text: null } },
    })} />)
    expect(screen.getByText('Answered')).toBeInTheDocument()
    expect(screen.getByText('立即重试')).toBeInTheDocument()
    expect(screen.queryByRole('option')).not.toBeInTheDocument()
  })
})
