import { useState, type ReactNode } from 'react'
import { AlertCircle, AlertTriangle, ChevronDown, Plus, Sparkles, X } from 'lucide-react'
import { useLang, useT } from '../../components/i18n'
import { Button, IconButton } from '../../components/Button'
import { Select, TextArea } from '../../settings/public/controls'
import { BotAvatar } from '../bots/BotAvatar'
import { resolveBotByRef, useBotsSnapshot } from '../bots/botsStore'
import { catalogEntry, nodeVisualTone } from './nodeCatalog'
import { slotForNodeType } from './agentModel'
import { dataFields, insertReference, templateFields, upstreamNodes } from './workflowData'
import type { Automation, AutomationRun, FlowNode, NodeOutput, ValidationIssue } from '../../api/automationContracts'
import { isAttachmentType, isStepType, isTriggerType } from './nodeSemantics'

function formatTimestamp(iso: string) {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return date.toLocaleString(undefined, {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  })
}

export function WorkflowWorkbench({ graph, node, run, running, issues, onChange, onTest, onClose, children }: {
  graph: Automation; node: FlowNode; run: AutomationRun | null; running: boolean; issues: ValidationIssue[]
  onChange: (node: FlowNode) => void; onTest: (input: NodeOutput) => Promise<void>; onClose?: () => void; children: ReactNode
}) {
  const t = useT()
  const english = useLang() === 'en'
  const say = (zh: string, en: string) => english ? en : zh
  const [tab, setTab] = useState<'params' | 'input' | 'output'>('params')
  const [inputMode, setInputMode] = useState('cache')
  const [text, setText] = useState('')
  const [json, setJson] = useState('{}')
  const [error, setError] = useState('')
  const [target, setTarget] = useState('')
  const [pending, setPending] = useState(false)

  const { bots } = useBotsSnapshot()
  const entry = catalogEntry(node.type)
  const Icon = entry?.icon
  const tone = nodeVisualTone(node.type)
  const selectedBot = node.type === 'action.bot' && node.data.bot?.botId
    ? resolveBotByRef(bots, { id: node.data.bot.botId, name: node.data.bot.botId }) ?? null
    : null
  const slot = slotForNodeType(node.type)
  const kind = isTriggerType(node.type)
    ? t.chatAutomationKindTrigger
    : String(node.type).startsWith('logic.')
      ? t.chatAutomationKindLogic
      : slot
        ? t.chatAutomationKindSlot
        : t.chatAutomationKindAction

  const ownerId = isAttachmentType(node.type)
    ? graph.edges.find((edge) => edge.source === node.id)?.target ?? node.id : node.id
  const record = run?.nodes.find((item) => item.nodeId === ownerId)
  const contextId = node.type === 'action.agent' ? graph.edges.find((edge) => edge.target === node.id && edge.targetHandle === 'context')?.source : undefined
  const parameterNode = graph.nodes.find((item) => item.id === contextId) ?? node
  const fields = templateFields(parameterNode)
  const targetPath = fields.some((field) => field.path === target) ? target : fields[0]?.path

  const fieldLabel = (path: string) => {
    const labels: Record<string, string> = {
      'http.url': say('请求地址', 'Request URL'), 'http.headers': say('请求头', 'Headers'), 'http.body': say('请求正文', 'Request body'),
      'notify.body': say('通知内容', 'Notification body'), 'file.path': say('文件路径', 'File path'), 'file.content': say('文件内容', 'File content'),
      'command.command': say('执行命令', 'Command'), 'command.cwd': say('工作目录', 'Working directory'), 'clipboard.text': say('剪贴板文本', 'Clipboard text'),
      'bot.prompt': say('任务指令', 'Instructions'), 'bot.subject': say('移交主题', 'Handoff subject'),
      'agent.prompt': say('Agent 提示词', 'Agent prompt'), 'if.value': say('比较值', 'Comparison value'),
    }
    const index = path.match(/\.(\d+)\.value$/)?.[1]
    return labels[path] ?? (index ? `${say('第', 'Value ')}${Number(index) + 1}${say('项的值', '')}` : path)
  }

  const ancestors = upstreamNodes(graph, node.id)
  const cached = record?.input

  const test = async () => {
    setError('')
    try {
      const input = inputMode === 'cache' ? cached : { text, json: JSON.parse(json) as unknown }
      if (!input) throw new Error(say('没有缓存输入，请填写测试数据。', 'No cached input. Enter test data.'))
      setPending(true)
      await onTest(input)
      setTab('output')
    } catch (err) { setError(err instanceof Error ? err.message : String(err)) }
    finally { setPending(false) }
  }

  return (
    <div className="kv-workbench">
      <header className="kv-automation-sheet-top">
        <div className="kv-automation-side-head">
          <div className="kv-automation-side-head-main">
            {selectedBot ? (
              <span className="kv-automation-inspector-icon kv-automation-bot-avatar-badge" aria-hidden>
                <BotAvatar avatar={selectedBot.avatar} color={selectedBot.color} size={26} paused={selectedBot.paused} />
              </span>
            ) : Icon ? (
              <span className={`kv-automation-tone-badge kv-automation-inspector-icon is-tone-${tone}`} aria-hidden>
                <Icon size={16} strokeWidth={1.75} />
              </span>
            ) : null}
            <div className="min-w-0 flex-1">
              <div className="kv-automation-inspector-kicker">{kind}</div>
              <h2 className="kv-automation-inspector-title">{node.data.label || entry?.label(t)}</h2>
            </div>
          </div>
          {node.data.disabled ? (
            <span className="kv-automation-node-pill">{t.chatAutomationNodeSkipped}</span>
          ) : null}
          {onClose ? (
            <IconButton size="xs" variant="ghost" label={t.cancel} onClick={onClose}>
              <X size={14} />
            </IconButton>
          ) : null}
        </div>
        <div className="kv-seg kv-workbench-tabs" role="tablist" aria-label={say('节点工作台', 'Node workbench')}>
          {(['params', 'input', 'output'] as const).map((value, index) => (
            <button
              key={value}
              type="button"
              role="tab"
              className={tab === value ? 'active' : ''}
              aria-selected={tab === value}
              onClick={() => setTab(value)}
            >
              {[say('参数', 'Parameters'), say('输入 / 测试', 'Input / Test'), say('输出', 'Output')][index]}
            </button>
          ))}
        </div>
      </header>

      <div className="kv-workbench-content custom-scrollbar" role="tabpanel">
        {issues.length > 0 && (
          <ul className="kv-workbench-issues" aria-label={say('配置问题', 'Configuration issues')}>
            {issues.map((issue, index) => (
              <li key={index} data-severity={issue.severity}>
                {issue.severity === 'error' ? <AlertCircle size={13} aria-hidden /> : <AlertTriangle size={13} aria-hidden />}
                <span>{issue.message}</span>
              </li>
            ))}
          </ul>
        )}

        {tab === 'params' && (
          <>
            {children}
            {fields.length > 0 && (
              <details className="kv-workbench-upstream" open={ancestors.length > 0}>
                <summary>
                  <span className="inline-flex items-center gap-1.5">
                    <Sparkles size={12} strokeWidth={2} aria-hidden />
                    {say('插入上游数据', 'Insert upstream data')}
                  </span>
                  <ChevronDown size={13} strokeWidth={2} aria-hidden />
                </summary>
                <div className="kv-workbench-upstream-body">
                  <div className="kv-workbench-field-label">
                    <span>{say('插入到参数末尾', 'Append to parameter')}</span>
                    <Select
                      value={targetPath ?? ''}
                      onChange={setTarget}
                      ariaLabel={say('插入到参数末尾', 'Append to parameter')}
                      options={fields.map((field) => ({ value: field.path, label: fieldLabel(field.path) }))}
                    />
                  </div>
                  {targetPath && (
                    <details className="kv-workbench-source">
                      <summary>{say('当前参数内容', 'Current parameter value')}</summary>
                      <div className="kv-workbench-source-fields">
                        <pre className="kv-workbench-code custom-scrollbar">{fields.find((field) => field.path === targetPath)?.value || '—'}</pre>
                      </div>
                    </details>
                  )}
                  {ancestors.length === 0 ? (
                    <p className="kv-automation-inspector-note">{say('先连接上游节点，再选择数据。', 'Connect an upstream node to select its data.')}</p>
                  ) : (
                    ancestors.map((source) => {
                      const result = run?.nodes.find((item) => item.nodeId === source.id)?.result ?? cached?.sources?.[source.id]
                      const data = result ? { text: result.text, json: result.json } : null
                      const options = data ? dataFields(data).filter((field) => field.pointer) : [{ pointer: '/text', value: undefined }, { pointer: '/json', value: undefined }]
                      return (
                        <details key={source.id} className="kv-workbench-source">
                          <summary>{source.data.label || source.type} {!result && say('（尚无样本）', '(no sample)')}</summary>
                          <div className="kv-workbench-source-fields">
                            {options.map((field) => (
                              <button
                                type="button"
                                className="kv-workbench-field"
                                key={field.pointer}
                                title={say('点击插入引用', 'Click to insert reference')}
                                onClick={() => targetPath && onChange(insertReference(parameterNode, targetPath, `{{nodes.${source.id}#${field.pointer}}}`))}
                              >
                                <span className="kv-workbench-field-copy">
                                  <code>{field.pointer}</code>
                                  <small>{field.value === undefined ? '—' : JSON.stringify(field.value)?.slice(0, 100)}</small>
                                </span>
                                <Plus size={12} strokeWidth={2.2} className="kv-workbench-field-plus" aria-hidden />
                              </button>
                            ))}
                          </div>
                        </details>
                      )
                    })
                  )}
                </div>
              </details>
            )}
          </>
        )}

        {tab === 'input' && (
          <div className="kv-workbench-data">
            <section className="kv-workbench-card">
              <h3>{say('节点实际输入', 'Recorded input')}</h3>
              {cached ? (
                <DataTree value={{ text: cached.text, json: cached.json }} />
              ) : (
                <p>{say('尚无输入记录，或记录超过保存上限。', 'No input recorded, or snapshot exceeded the storage limit.')}</p>
              )}
            </section>

            {isStepType(node.type) && (
              <section className="kv-workbench-card">
                <h3>{say('单节点测试', 'Test this node')}</h3>
                <p>{say('仅执行当前节点。文件写入、命令和通知等操作会真实执行。', 'Runs only this node. Writes, commands and notifications execute normally.')}</p>
                <div className="kv-workbench-field-label">
                  <span>{say('测试输入', 'Test input')}</span>
                  <Select
                    value={inputMode}
                    onChange={setInputMode}
                    ariaLabel={say('测试输入', 'Test input')}
                    options={[
                      { value: 'cache', label: say('使用本次记录的输入', 'Use recorded input') },
                      { value: 'custom', label: say('填写测试数据', 'Enter test data') },
                    ]}
                  />
                </div>
                {inputMode === 'custom' && (
                  <>
                    <label className="kv-workbench-field-label">
                      {say('文本输入', 'Text input')}
                      <TextArea rows={4} value={text} onChange={setText} />
                    </label>
                    <label className="kv-workbench-field-label">
                      JSON
                      <TextArea rows={6} mono value={json} onChange={setJson} />
                    </label>
                    <p>{say('自定义输入支持 {{output}} 和 {{json.*}}；跨节点引用请使用缓存输入。', 'Custom input supports {{output}} and {{json.*}}; use recorded input for node references.')}</p>
                  </>
                )}
                <Button
                  variant="primary"
                  size="sm"
                  fullWidth
                  onClick={() => void test()}
                  disabled={running || pending || !!node.data.disabled || (inputMode === 'cache' && !cached)}
                >
                  {say('测试当前节点', 'Test this node')}
                </Button>
                {error && <p className="kv-workbench-alert" role="alert">{error}</p>}
              </section>
            )}
          </div>
        )}

        {tab === 'output' && (
          <div className="kv-workbench-data">
            <section className="kv-workbench-card">
              <h3>{say('运行输出', 'Run output')}</h3>
              {run && (
                <p>
                  {run.origin === 'test' ? say('单节点测试', 'Node test') : say('流程运行', 'Workflow run')}
                  {' · '}
                  {formatTimestamp(run.startedAt)}
                </p>
              )}
              {record?.error && <p className="kv-workbench-alert" role="alert">{record.error}</p>}
              {record?.result ? (
                <DataTree value={{ text: record.result.text, json: record.result.json }} />
              ) : record?.output ? (
                <pre className="kv-workbench-code custom-scrollbar">{record.output}</pre>
              ) : (
                <p>{say('尚无输出，或完整记录超过保存上限。', 'No output yet, or full snapshot exceeded the storage limit.')}</p>
              )}
            </section>
          </div>
        )}
      </div>
    </div>
  )
}

function DataTree({ value, depth = 0 }: { value: unknown; depth?: number }) {
  if (!value || typeof value !== 'object' || depth >= 8) {
    return <pre className="kv-workbench-code custom-scrollbar">{JSON.stringify(value, null, 2)?.slice(0, 10000)}</pre>
  }
  const entries = Object.entries(value)
  return (
    <div className="kv-data-tree">
      {entries.slice(0, 100).map(([key, child]) => (
        <details key={key} open={depth < 1}>
          <summary>
            {key} <small>{Array.isArray(child) ? `[${child.length}]` : typeof child}</small>
          </summary>
          <DataTree value={child} depth={depth + 1} />
        </details>
      ))}
      {entries.length > 100 && <p>… +{entries.length - 100}</p>}
    </div>
  )
}
