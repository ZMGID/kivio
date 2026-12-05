import { useContext, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { useT, type I18n } from '../components/i18n'
import { AsyncQuestionsContext } from './asyncQuestionsContext'
import { codexAsyncReplyEnvelope } from './asyncQuestionReply'
import type { ChangeEvent as ReactChangeEvent, KeyboardEvent as ReactKeyboardEvent, MouseEvent as ReactMouseEvent } from 'react'
import {
  ArrowRight,
  Check,
  ChevronLeft,
  ChevronRight,
  Loader2,
  MessageSquareMore,
  Pencil,
  Send,
  X,
  XCircle,
} from 'lucide-react'
import { api } from '../api/tauri'
import { Button, IconButton } from '../components/Button'
import type {
  AskUserAnswer,
  AskUserOption,
  AskUserPhase,
  AskUserQuestion,
  AskUserStructuredContent,
  ToolCallRecord,
} from './types'
import { createAskUserDraftStorage, type AskUserDraft, type AskUserDraftStorage, type DraftAnswer } from './askUserTools'

interface AskUserBlockProps {
  toolCall: ToolCallRecord
  interactionId?: string
  /** `docked` = 吊在输入框上方的那张主面板（用户在这里作答）；
   *  `inline` = 消息流里的痕迹，待答时只留一行「等待你回答」，答完显示答案摘要。
   *  两处同时渲染整张卡会出现两个可作答的副本。 */
  variant?: 'docked' | 'inline'
  draftStorage?: AskUserDraftStorage | null
  /** 作答/跳过成功后通知宿主收起这张面板。 */
  onResolved?: () => void
}

interface ParsedAskUser {
  async?: boolean
  title: string
  phase: AskUserPhase | string
  questions: AskUserQuestion[]
  answers: Record<string, AskUserAnswer>
}

function objectValue(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' && !Array.isArray(value)
    ? value as Record<string, unknown>
    : null
}

function compactText(text: string, max = 180): string {
  const cleaned = text.replace(/\s+/g, ' ').trim()
  if (cleaned.length <= max) return cleaned
  return `${cleaned.slice(0, max).trimEnd()}...`
}

function parsedArguments(toolCall: ToolCallRecord): Record<string, unknown> | null {
  const value = toolCall.arguments ?? toolCall.args ?? toolCall.input
  if (!value) return null
  if (typeof value === 'object' && !Array.isArray(value)) return value as Record<string, unknown>
  if (typeof value !== 'string') return null
  try {
    const parsed = JSON.parse(value)
    return objectValue(parsed)
  } catch {
    return null
  }
}

function normalizeQuestions(value: unknown): AskUserQuestion[] {
  if (!Array.isArray(value)) return []
  const questions: AskUserQuestion[] = []
  for (const item of value) {
    const question = objectValue(item)
    if (!question) continue
    const id = typeof question.id === 'string' ? question.id.trim() : ''
    const prompt = typeof question.prompt === 'string' ? question.prompt.trim() : ''
    const options = Array.isArray(question.options)
      ? question.options
        .map((option) => normalizeOption(option))
        .filter((option): option is AskUserOption => Boolean(option))
      : []
    const multiple = question.allow_multiple === true || question.allowMultiple === true
    const custom = question.allow_custom === true || question.allowCustom === true
    const valueSchema = objectValue(question.value_schema ?? question.valueSchema) ?? undefined
    const defaultValue = typeof question.defaultValue === 'string'
      ? question.defaultValue
      : typeof question.default_value === 'string' ? question.default_value : undefined
    // 内置问题仍要求两个选项；schema 枚举允许单一合法值，纯文本允许零选项。
    if (!id || !prompt || (options.length < (valueSchema ? 1 : 2) && !custom)) continue
    questions.push({
      id,
      prompt,
      isSecret: question.isSecret === true || question.is_secret === true,
      required: question.required !== false,
      value_schema: valueSchema,
      valueSchema,
      defaultValue,
      options,
      allow_multiple: multiple,
      allowMultiple: multiple,
      allow_custom: custom,
      allowCustom: custom,
    })
  }
  return questions
}

function normalizeOption(value: unknown): AskUserOption | null {
  const option = objectValue(value)
  if (!option) return null
  const id = typeof option.id === 'string' ? option.id.trim() : ''
  const label = typeof option.label === 'string' ? option.label.trim() : ''
  const description = typeof option.description === 'string' ? option.description.trim() : ''
  if (!id || !label) return null
  return {
    id,
    label,
    description: description || undefined,
  }
}

function normalizeAnswers(value: unknown): Record<string, AskUserAnswer> {
  const raw = objectValue(value)
  if (!raw) return {}
  return Object.fromEntries(
    Object.entries(raw).map(([questionId, answer]) => {
      const normalized = normalizeAnswer(answer)
      return [questionId, normalized]
    }),
  )
}

function normalizeAnswer(value: unknown): AskUserAnswer {
  const answer = objectValue(value)
  if (!answer) return { selected_option_ids: [], selectedOptionIds: [], custom_text: null, customText: null }
  const selected = Array.isArray(answer.selected_option_ids)
    ? answer.selected_option_ids
    : Array.isArray(answer.selectedOptionIds)
      ? answer.selectedOptionIds
      : []
  const selectedOptionIds = selected
    .filter((item): item is string => typeof item === 'string')
    .map((item) => item.trim())
    .filter(Boolean)
  const customText = typeof answer.custom_text === 'string'
    ? answer.custom_text
    : typeof answer.customText === 'string'
      ? answer.customText
      : null
  return {
    selected_option_ids: selectedOptionIds,
    selectedOptionIds,
    custom_text: customText,
    customText,
  }
}

function parseAskUser(toolCall: ToolCallRecord, fallbackTitle: string): ParsedAskUser | null {
  const structured = objectValue(toolCall.structured_content ?? toolCall.structuredContent) as AskUserStructuredContent | null
  const askUser = objectValue(structured?.askUser)
  if (askUser) {
    const questions = normalizeQuestions(askUser.questions)
    if (questions.length > 0) {
      return {
        async: askUser.async === true,
        title: typeof askUser.title === 'string' && askUser.title.trim()
          ? askUser.title.trim()
          : fallbackTitle,
        phase: typeof askUser.phase === 'string' ? askUser.phase : 'awaiting',
        questions,
        answers: normalizeAnswers(askUser.answers),
      }
    }
  }

  const args = parsedArguments(toolCall)
  const questions = normalizeQuestions(args?.questions)
  if (!questions.length) return null
  return {
    title: typeof args?.title === 'string' && args.title.trim() ? args.title.trim() : fallbackTitle,
    phase: toolCall.status === 'cancelled' ? 'cancelled' : 'awaiting',
    questions,
    answers: {},
  }
}

function answerSelectedIds(answer?: AskUserAnswer): string[] {
  return answer?.selected_option_ids ?? answer?.selectedOptionIds ?? []
}

function answerCustomText(answer?: AskUserAnswer): string {
  return answer?.custom_text ?? answer?.customText ?? ''
}

function allowMultiple(question: AskUserQuestion): boolean {
  return question.allow_multiple === true || question.allowMultiple === true
}

function allowCustom(question: AskUserQuestion): boolean {
  return question.allow_custom === true || question.allowCustom === true
}

function stringValue(question: AskUserQuestion): boolean {
  return question.options.length === 0 && (question.value_schema ?? question.valueSchema)?.type === 'string'
}

function draftCustomText(question: AskUserQuestion, answer: DraftAnswer): string | null {
  if (!allowCustom(question)) return null
  if (question.isSecret) return answer.customText || null
  // Schema and prefilled strings preserve explicit empty values and whitespace.
  if ((stringValue(question) || question.defaultValue !== undefined) && answer.customTextEdited) return answer.customText
  return answer.customText.trim() || null
}

function draftHasAnswer(question: AskUserQuestion, answer?: DraftAnswer): boolean {
  if (!answer) return false
  const hasSelection = answer.selectedOptionIds.length > 0
  const hasCustom = draftCustomText(question, answer) !== null
  return hasSelection || hasCustom
}

function canSubmitQuestion(question: AskUserQuestion, answer?: DraftAnswer): boolean {
  const schema = question.valueSchema
  if (!draftHasAnswer(question, answer)) {
    return question.required === false || (schema?.type === 'array' && !schema.minItems)
  }
  if (schema?.type !== 'array') return true
  const count = answer?.selectedOptionIds.length ?? 0
  return !(typeof schema.minItems === 'number' && count < schema.minItems)
    && !(typeof schema.maxItems === 'number' && count > schema.maxItems)
}

function multipleChoiceHint(question: AskUserQuestion, t: I18n): string {
  const schema = question.valueSchema
  if (typeof schema?.minItems !== 'number' && typeof schema?.maxItems !== 'number') return t.chatAskMultiple
  const min = typeof schema.minItems === 'number' ? schema.minItems : 0
  const max = Math.min(Number(schema.maxItems ?? question.options.length), question.options.length)
  return t.chatAskSelectCount.replace('{count}', min === max ? String(min) : `${min}–${max}`)
}

function createDraft(parsed: ParsedAskUser | null): Record<string, DraftAnswer> {
  if (!parsed) return {}
  return Object.fromEntries(parsed.questions.map((question) => {
    const answer = parsed.answers[question.id]
    const initialText = answer ? answerCustomText(answer) : question.defaultValue
    return [
      question.id,
      {
        selectedOptionIds: answerSelectedIds(answer),
        customText: initialText ?? '',
        customTextEdited: answer
          ? typeof (answer.custom_text ?? answer.customText) === 'string'
          : initialText !== undefined,
      },
    ]
  }))
}

function firstUnansweredIndex(parsed: ParsedAskUser | null, draft: Record<string, DraftAnswer>): number {
  if (!parsed) return 0
  const index = parsed.questions.findIndex((question) => !draftHasAnswer(question, draft[question.id]))
  return index >= 0 ? index : 0
}

function loadAskUserDraft(parsed: ParsedAskUser | null, signature: string, storage: AskUserDraftStorage): AskUserDraft {
  const saved = storage.read()
  if (saved?.signature === signature) return saved
  const answers = createDraft(parsed)
  return { signature, answers, questionIndex: firstUnansweredIndex(parsed, answers) }
}

function phaseLabel(phase: string, t: I18n): string {
  switch (phase) {
    case 'answered':
      return t.chatAskAnswered
    case 'skipped':
      return t.chatAskSkipped
    case 'timeout':
      return t.chatAskTimedOut
    case 'cancelled':
      return t.chatAskCancelled
    default:
      return t.chatAskWaiting
  }
}

function optionLabel(question: AskUserQuestion, optionId: string): string {
  return question.options.find((option) => option.id === optionId)?.label ?? optionId
}

function readonlySummary(question: AskUserQuestion, answer: AskUserAnswer | undefined, phase: string, t: I18n): string {
  if (question.isSecret) return phase === 'answered' ? t.chatAskPrivateAnswer : t.chatAskUnanswered
  const labels = answerSelectedIds(answer).map((optionId) => optionLabel(question, optionId))
  const custom = answerCustomText(answer)
  return [...labels, custom].filter(Boolean).join(' · ') || t.chatAskUnanswered
}

function phaseTone(phase: string): string {
  switch (phase) {
    case 'answered':
      return 'text-success'
    case 'skipped':
    case 'timeout':
    case 'cancelled':
      return 'text-neutral-400 dark:text-neutral-500'
    default:
      return 'text-neutral-400 dark:text-neutral-500'
  }
}

function preventMouseFocus(event: ReactMouseEvent<HTMLButtonElement>) {
  event.preventDefault()
}

export function AskUserBlock({ toolCall, interactionId, variant = 'inline', onResolved, draftStorage }: AskUserBlockProps) {
  const t = useT()
  const asyncQuestions = useContext(AsyncQuestionsContext)
  const parsed = useMemo(() => parseAskUser(toolCall, t.chatAskNeedsConfirm), [toolCall, t.chatAskNeedsConfirm])
  const parsedRef = useRef(parsed)
  parsedRef.current = parsed
  const docked = variant === 'docked'
  const signature = useMemo(() => JSON.stringify([
    toolCall.id,
    parsed?.questions.map((question) => [question.id, question.options.map((option) => option.id)]),
  ]), [toolCall.id, parsed?.questions])
  const optionsRef = useRef<HTMLDivElement>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const customInputRef = useRef<HTMLInputElement | HTMLTextAreaElement | null>(null)
  const [localInteraction] = useState(createAskUserDraftStorage)
  const interaction = draftStorage ?? localInteraction
  const { submitting, error: submitError } = useSyncExternalStore(interaction.subscribe, interaction.submission, interaction.submission)
  const [draft, setDraft] = useState(() => loadAskUserDraft(parsed, signature, interaction))
  const draftRef = useRef(draft)
  /** 键盘光标（与「已选中」是两回事：光标只是高亮，Enter 才落选）。 */
  const [activeIndex, setActiveIndex] = useState(0)
  const questionCount = parsed?.questions.length ?? 0
  const visibleIndex = questionCount > 0 ? Math.min(draft.questionIndex, questionCount - 1) : 0
  const updateDraft = (answers: AskUserDraft['answers'], questionIndex: number) => {
    const next = { signature, answers, questionIndex }
    draftRef.current = next
    setDraft(next)
    const sharedAnswers = { ...answers }
    for (const question of parsed?.questions ?? []) {
      if (question.isSecret) delete sharedAnswers[question.id]
    }
    interaction.write({ ...next, answers: sharedAnswers })
  }

  useEffect(() => {
    if (draftRef.current.signature === signature) return
    const nextDraft = loadAskUserDraft(parsedRef.current, signature, interaction)
    draftRef.current = nextDraft
    setDraft(nextDraft)
  }, [interaction, signature])

  useLayoutEffect(() => {
    const el = listRef.current
    if (el) el.scrollTop = 0
    setActiveIndex(0)
    // 换题会重建整个选项区：在自定义框里按 Enter 翻页时，输入框随之卸载、焦点掉到 body，
    // 后面的 ↑↓ / Enter / 数字键就全失效。
    if (docked && parsedRef.current?.phase === 'awaiting') listRef.current?.focus({ preventScroll: true })
  }, [toolCall.id, visibleIndex, docked])

  // 卡片一出现就把焦点收到选项列表上：这一刻整轮生成都停在这里等答复，键盘直接能用
  // （↑↓ / Enter / 数字键）。与审批卡同一套取舍 —— 那边也是让主按钮 autoFocus，
  // 否则焦点留在输入框里、数字键会被当成正文输入。**只有 docked 那张抢焦点**：
  // 消息流里的痕迹不该把光标从输入框里拽走。
  useEffect(() => {
    if (!docked || parsed?.phase !== 'awaiting') return
    listRef.current?.focus({ preventScroll: true })
  }, [docked, toolCall.id, parsed?.phase])

  if (!parsed) {
    return (
      <div className="not-prose mb-2 inline-flex max-w-full items-center gap-1.5 rounded-md py-0.5 text-[12px] leading-5 text-neutral-400 dark:text-neutral-500">
        <MessageSquareMore size={12} strokeWidth={1.9} className="shrink-0" />
        <span className="truncate">{t.chatAskWaitingConfirm}</span>
      </div>
    )
  }

  // 消息流里的痕迹：待答时只留一行。整张可作答的卡片吊在输入框上方（docked），
  // 两处都渲染整张会出现两个能点的副本、焦点也会打架。
  if ((!docked || !interactionId) && parsed.phase === 'awaiting' && !parsed.async) {
    return (
      <div className="not-prose mb-2 inline-flex max-w-full items-center gap-1.5 rounded-md py-0.5 text-[12px] leading-5 text-neutral-400 dark:text-neutral-500">
        <MessageSquareMore size={12} strokeWidth={1.9} className="shrink-0" />
        <span className="truncate">{t.chatAskWaitingAnswer}</span>
      </div>
    )
  }

  const awaiting = parsed.phase === 'awaiting'
    && (!parsed.async || Boolean(asyncQuestions && !asyncQuestions.closedIds.has(toolCall.id)))
  const currentQuestion = parsed.questions[visibleIndex]
  const currentAnswer = currentQuestion
    ? draft.answers[currentQuestion.id] ?? { selectedOptionIds: [], customText: '' }
    : { selectedOptionIds: [], customText: '' }
  const allAnswered = parsed.questions.every((question) => canSubmitQuestion(question, draft.answers[question.id]))
  const currentAnswered = currentQuestion ? canSubmitQuestion(currentQuestion, currentAnswer) : false
  const isLastQuestion = visibleIndex >= parsed.questions.length - 1
  /** 单题（绝大多数情况）不显示进度条与上一题/下一题 —— 一道题的「1/1」和翻页键是纯噪声。 */
  const multiQuestion = parsed.questions.length > 1
  const multiSelect = currentQuestion ? allowMultiple(currentQuestion) : false
  /** 单题单选：点一下就是答案，不再要一次「提交」。多选要攒、多题要翻，那两种才留提交键。 */
  const answerOnPick = !multiQuestion && !multiSelect
  const optionCount = currentQuestion?.options.length ?? 0
  /** 键盘光标可停的行数：选项 +（有自定义时）那一行。 */
  const rowCount = optionCount + (currentQuestion && allowCustom(currentQuestion) ? 1 : 0)
  const multiline = !currentQuestion?.isSecret && (
    (toolCall.name ?? toolCall.toolName ?? toolCall.tool_name ?? '').toLowerCase() === 'piextensioneditor'
    || /[\r\n]/.test(currentQuestion?.defaultValue ?? '')
  )
  const CustomInput = multiline ? 'textarea' : 'input'

  /** 纯函数：把「这一题选了这个选项」应用到草稿上。抽出来是因为「选中即提交」要**同步**拿到
   *  新草稿 —— `setDraft` 之后 `draft` 还是旧值，直接提交会把空答案发出去。 */
  const draftWithSelection = (
    current: Record<string, DraftAnswer>,
    question: AskUserQuestion,
    optionId: string,
  ): Record<string, DraftAnswer> => {
    const existing = current[question.id] ?? { selectedOptionIds: [], customText: '' }
    const selectedOptionIds = allowMultiple(question)
      ? existing.selectedOptionIds.includes(optionId)
        ? existing.selectedOptionIds.filter((item) => item !== optionId)
        : [...existing.selectedOptionIds, optionId]
      : [optionId]
    // 单选题的选项与自定义文字互斥：否则「先打了字、又点了选项」会把两个答案一起交上去。
    const exclusive = !allowMultiple(question)
    return {
      ...current,
      [question.id]: exclusive
        ? { selectedOptionIds, customText: '', customTextEdited: false }
        : { ...existing, selectedOptionIds },
    }
  }

  /** 点一行选项。单题单选时**直接落答案**（把新草稿同步传下去），不用再点提交。 */
  const pickOption = (question: AskUserQuestion, optionId: string) => {
    if (interaction.submission().submitting) return
    const next = draftWithSelection(draftRef.current.answers, question, optionId)
    const questionIndex = parsed.questions.findIndex((item) => item.id === question.id)
    updateDraft(next, !allowMultiple(question) && questionIndex >= 0
      ? Math.min(questionIndex + 1, parsed.questions.length - 1) : draftRef.current.questionIndex)
    if (answerOnPick) void submit(false, next)
  }

  const handleListKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!currentQuestion || submitting) return
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const delta = event.key === 'ArrowDown' ? 1 : -1
      const next = Math.min(rowCount - 1, Math.max(0, activeIndex + delta))
      setActiveIndex(next)
      if (next === optionCount) customInputRef.current?.focus({ preventScroll: true })
      const row = optionsRef.current?.children[next]
      if (row instanceof HTMLElement) {
        const bounds = event.currentTarget.getBoundingClientRect()
        const option = row.getBoundingClientRect()
        if (option.top < bounds.top) event.currentTarget.scrollTop -= bounds.top - option.top
        else if (option.bottom > bounds.bottom) event.currentTarget.scrollTop += option.bottom - bounds.bottom
      }
      return
    }
    if (event.key === 'Enter') {
      event.preventDefault()
      const option = currentQuestion.options[activeIndex]
      if (option) pickOption(currentQuestion, option.id)
      else customInputRef.current?.focus()
      return
    }
    // 数字键直选（与审批卡的 1/2/3 同一套肌肉记忆）。
    const digit = Number(event.key)
    if (Number.isInteger(digit) && digit >= 1 && digit <= optionCount) {
      event.preventDefault()
      setActiveIndex(digit - 1)
      pickOption(currentQuestion, currentQuestion.options[digit - 1].id)
    }
  }

  const setCustomText = (questionId: string, customText: string) => {
    if (interaction.submission().submitting) return
    const question = parsed.questions.find((item) => item.id === questionId)
    const exclusive = question && !allowMultiple(question)
    const next = {
      ...draftRef.current.answers,
      [questionId]: {
        selectedOptionIds: exclusive && (customText.trim() || question?.defaultValue !== undefined)
          ? []
          : draftRef.current.answers[questionId]?.selectedOptionIds ?? [],
        customText,
        customTextEdited: true,
      },
    }
    updateDraft(next, draftRef.current.questionIndex)
  }

  const goPrevious = () => {
    updateDraft(draftRef.current.answers, Math.max(0, draftRef.current.questionIndex - 1))
  }

  const goNext = () => {
    updateDraft(draftRef.current.answers, Math.min(parsed.questions.length - 1, draftRef.current.questionIndex + 1))
  }

  const submit = async (skipped: boolean, draftOverride?: Record<string, DraftAnswer>) => {
    if (!parsed.async && !interactionId) return
    // 用镜像而不是 `draft`：自定义输入框按 Enter 时，那一次 onChange 的值还没进渲染。
    const source = draftOverride ?? draftRef.current.answers
    await interaction.submit(async () => {
      const answers = Object.fromEntries(parsed.questions
        .filter((question) => question.required !== false || draftHasAnswer(question, source[question.id]))
        .map((question) => {
          const answer = source[question.id] ?? { selectedOptionIds: [], customText: '' }
          const customText = draftCustomText(question, answer)
          return [
            question.id,
            {
              selected_option_ids: answer.selectedOptionIds,
              custom_text: customText,
            },
          ]
        }))
      if (parsed.async) {
        if (!asyncQuestions) throw new Error(t.chatAskCannotReply)
        const replies = parsed.questions.flatMap((question) => {
          const answer = answers[question.id]
          if (!answer) return []
          const labels = answer.selected_option_ids.map((id) => optionLabel(question, id))
          if (answer.custom_text) labels.push(answer.custom_text)
          return [{ index: Number(question.id), question: question.prompt, answer: labels.join('；') }]
        })
        // Codex 认得出这个信封：别的客户端会收起同一张卡、历史里也记成「答复」。
        const text = codexAsyncReplyEnvelope(toolCall.id, replies)
          ?? replies.map((reply) => `${reply.question}\n${reply.answer}`).join('\n\n')
        await asyncQuestions.reply(toolCall.id, skipped ? null : text)
      } else if (interactionId) {
        await api.chatSubmitUserChoice(interactionId, skipped ? {} : answers, skipped)
      }
      // 答复成功后立即通知宿主收起面板；失败则保留面板供用户重试。
      if (parsed.questions.some((question) => question.isSecret)) updateDraft({}, 0)
      onResolved?.()
    })
  }

  return (
    <div aria-busy={submitting} className={`not-prose w-full overflow-hidden rounded-2xl border border-neutral-200/70 bg-[var(--theme-surface)]/95 text-[12px] leading-5 text-neutral-700 ${
      // 只有吊在输入框上方那张才有投影（它是浮在对话之上的层）。消息流里的那块是**内容**，
      // 带投影会在浅灰底上糊出一条脏影子 —— 与旁边其它工具卡（无投影）也不是一套。
      docked
        ? 'shadow-[0_14px_36px_-28px_rgba(0,0,0,0.5),0_1px_2px_rgba(0,0,0,0.035)]'
        : 'my-2 max-w-[min(100%,38rem)]'
    }`}>
      {/* 标题行：问题本身当标题（原来是「需要确认」当标题、问题降到正文，主次颠倒）。
          右侧是翻页 + 跳过，同参考图的 `‹ 1 of 4 ›  ×`。 */}
      <div className="flex items-start gap-3 px-3.5 pt-3 pb-2">
        <div className="min-w-0 flex-1 text-[14px] font-semibold leading-6 text-neutral-950">
          {awaiting && currentQuestion ? currentQuestion.prompt : compactText(parsed.title, 96)}
          {awaiting && currentQuestion?.required === false && (
            <span className="ml-1.5 text-[11px] font-normal text-neutral-400 dark:text-neutral-500">{t.chatAskOptional}</span>
          )}
          {awaiting && currentQuestion && multiSelect && (
            <span className="ml-1.5 align-[1px] text-[11px] font-normal text-neutral-400 dark:text-neutral-500">
              {multipleChoiceHint(currentQuestion, t)}
            </span>
          )}
        </div>
        <div className="flex shrink-0 items-center gap-0.5 pt-0.5">
          {awaiting && multiQuestion && (
            <>
              <IconButton
                label={t.chatAskPrev}
                size="xs"
                variant="ghost"
                disabled={visibleIndex === 0 || submitting}
                onMouseDown={preventMouseFocus}
                onClick={goPrevious}
              >
                <ChevronLeft size={14} strokeWidth={2} />
              </IconButton>
              <span className="px-0.5 text-[12px] tabular-nums text-neutral-500">
                {visibleIndex + 1}/{parsed.questions.length}
              </span>
              <IconButton
                label={t.chatAskNext}
                size="xs"
                variant="ghost"
                disabled={!currentAnswered || isLastQuestion || submitting}
                onMouseDown={preventMouseFocus}
                onClick={goNext}
              >
                <ChevronRight size={14} strokeWidth={2} />
              </IconButton>
            </>
          )}
          {awaiting ? (
            <IconButton
              label={t.chatAskSkip}
              size="xs"
              variant="ghost"
              disabled={submitting}
              onMouseDown={preventMouseFocus}
              onClick={() => void submit(true)}
            >
              {submitting ? <Loader2 size={14} className="animate-spin" /> : <X size={14} strokeWidth={2} />}
            </IconButton>
          ) : (
            <span className={`text-[11px] ${phaseTone(parsed.phase)}`}>{parsed.async ? t.chatAskCollapsed : phaseLabel(parsed.phase, t)}</span>
          )}
        </div>
      </div>

      {awaiting && currentQuestion ? (
        <>
          {/* 选项列表：整行 + 左侧编号 + 细分隔线；键盘光标那行整块高亮并露出 →。
              列表自己是焦点承载者（`tabIndex`），所以 ↑↓ / Enter / 数字键直接可用。 */}
          <div
            ref={listRef}
            role="listbox"
            aria-label={currentQuestion.prompt}
            tabIndex={0}
            onKeyDown={handleListKeyDown}
            className="chat-popover-scroll max-h-[17rem] overflow-y-auto px-2 pb-1 outline-none"
          >
            <div ref={optionsRef} key={visibleIndex} className="chat-motion-fade">
              {currentQuestion.options.map((option, index) => {
                const selected = currentAnswer.selectedOptionIds.includes(option.id)
                const active = index === activeIndex
                return (
                  <button
                    key={option.id}
                    type="button"
                    role="option"
                    aria-selected={selected}
                    disabled={submitting}
                    onMouseDown={preventMouseFocus}
                    onMouseEnter={() => setActiveIndex(index)}
                    onClick={() => pickOption(currentQuestion, option.id)}
                    className={`flex w-full items-center gap-3 rounded-xl px-1.5 py-2 text-left transition-colors ${
                      // 行之间不画线：当前行的底色已经把「在哪一行」说清楚了，再加分隔线就是两套
                      // 冗余的边界。也别改回「非当前行才加 border-t」—— 那会让行高随 hover 在
                      // 1px 之间变，整张面板（吊在输入框上方）跟着上下跳。尺寸绝不能随 hover 变。
                      active
                        ? 'bg-neutral-100'
                        : 'hover:bg-neutral-50'
                    }`}
                  >
                    <span
                      className={`grid size-6 shrink-0 place-items-center rounded-md text-[12px] font-medium tabular-nums transition-colors ${
                        selected
                          ? 'bg-neutral-900 text-neutral-50'
                          : 'bg-neutral-100 text-neutral-500'
                      }`}
                    >
                      {selected && multiSelect ? <Check size={13} strokeWidth={2.4} /> : index + 1}
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block break-words text-[13px] font-medium leading-5 text-neutral-900">
                        {option.label}
                      </span>
                      {option.description && (
                        <span className="mt-0.5 line-clamp-2 block break-words text-[12px] leading-4 text-neutral-500">
                          {option.description}
                        </span>
                      )}
                    </span>
                    {/* 箭头**始终占位**，只切换可见性：只在当前行渲染的话，它会挤掉标签的
                        可用宽度、长标签换行 ⇒ 行高变 ⇒ 鼠标一划整张面板就跳。 */}
                    <ArrowRight
                      size={14}
                      strokeWidth={2}
                      className={`shrink-0 text-neutral-400 transition-opacity dark:text-neutral-500 ${
                        active ? 'opacity-100' : 'opacity-0'
                      }`}
                    />
                  </button>
                )
              })}

              {allowCustom(currentQuestion) && (
                <div
                  className={`flex items-center gap-3 rounded-xl px-1.5 py-1.5 ${
                    // 同上：不画分隔线。
                    activeIndex === optionCount ? 'bg-neutral-100' : ''
                  }`}
                >
                  <span className="grid size-6 shrink-0 place-items-center rounded-md bg-neutral-100 text-neutral-400 dark:text-neutral-500">
                    <Pencil size={12} strokeWidth={2} />
                  </span>
                  <CustomInput
                    ref={(element: HTMLInputElement | HTMLTextAreaElement | null) => { customInputRef.current = element }}
                    type={currentQuestion.isSecret ? 'password' : undefined}
                    value={currentAnswer.customText}
                    disabled={submitting}
                    rows={multiline ? 4 : undefined}
                    autoCapitalize="off"
                    autoCorrect="off"
                    autoComplete="off"
                    spellCheck={false}
                    onFocus={() => setActiveIndex(optionCount)}
                    onChange={(event: ReactChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => setCustomText(currentQuestion.id, event.target.value)}
                    onKeyDown={(event: ReactKeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => {
                      // 输入框嵌在列表里：不拦住的话 ↑↓ / 数字键会被列表当成选项导航，
                      // 输入「1」就变成直选第 1 项并提交。
                      event.stopPropagation()
                      // 输入法选词的 Enter 不是提交（中文拼音候选会被当成答案发出去）。
                      if (event.nativeEvent.isComposing || event.keyCode === 229) return
                      if (multiline && event.key === 'Enter' && !event.ctrlKey && !event.metaKey) return
                      if (event.key === 'ArrowUp' && optionCount > 0) {
                        event.preventDefault()
                        setActiveIndex(optionCount - 1)
                        listRef.current?.focus({ preventScroll: true })
                        return
                      }
                      if (event.key !== 'Enter' || !draftHasAnswer(currentQuestion, draftRef.current.answers[currentQuestion.id])) return
                      event.preventDefault()
                      // 与点选项同一套流转：单题单选直接提交；多题则翻到下一题，最后一题凑齐了再提交。
                      if (answerOnPick) void submit(false)
                      else if (!isLastQuestion) goNext()
                      else if (allAnswered) void submit(false)
                    }}
                    placeholder={t.chatAskCustomPlaceholder}
                    className="custom-scrollbar min-w-0 flex-1 resize-none bg-transparent text-[13px] leading-5 outline-none placeholder:text-neutral-400 dark:placeholder:text-neutral-500"
                  />
                </div>
              )}
            </div>
          </div>

          <div className="flex items-center gap-2 px-3.5 pb-2.5 pt-1.5">
            <span className="min-w-0 flex-1 truncate text-[11px] text-neutral-400 dark:text-neutral-500">
              {multiline ? t.chatAskHintMultiline : `${t.chatAskHintSelect}${optionCount > 1 ? t.chatAskHintDigits.replace('{n}', String(Math.min(optionCount, 9))) : ''}`}
            </span>
            {(!answerOnPick
              || currentQuestion.required === false
              || (allowCustom(currentQuestion) && draftHasAnswer(currentQuestion, currentAnswer))) && (
              <Button
                variant="primary"
                size="sm"
                onMouseDown={preventMouseFocus}
                onClick={() => void submit(false)}
                disabled={!allAnswered || submitting}
              >
                {submitting ? <Loader2 size={12} className="animate-spin" /> : <Send size={12} strokeWidth={1.9} />}
                {t.chatAskSubmit}
              </Button>
            )}
          </div>
        </>
      ) : (
        /* 已作答：问题 + 用户选的答案逐条列出（参考 Claude Code 答完之后那块）。
           答案**不截断、不塞进右侧小药丸** —— 「我当时选了什么」是这块唯一的价值，
           截一半就等于没留下。 */
        <div className="chat-popover-scroll max-h-64 overflow-y-auto px-3.5 pb-3">
          <div className="space-y-2">
            {parsed.questions.map((question) => (
              <div key={question.id}>
                <div className="break-words text-[12px] font-medium leading-5 text-neutral-800">
                  {question.prompt}
                </div>
                <div className="mt-0.5 break-words text-[12px] leading-5 text-neutral-500">
                  {parsed.async ? t.chatAskQuestionCollapsed : readonlySummary(question, parsed.answers[question.id], parsed.phase, t)}
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      {submitError && (
        <div className="flex items-start gap-1.5 px-3.5 pb-2.5 text-[11px] leading-4 text-red-500">
          <XCircle size={13} strokeWidth={1.9} className="mt-0.5 shrink-0" />
          <span>{compactText(submitError, 180)}</span>
        </div>
      )}
    </div>
  )
}
