import { ErrorNotice } from '../../components/AppNotice'
import { notifyError } from '../../components/appNoticeStore'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  Background,
  BackgroundVariant,
  ConnectionLineType,
  MarkerType,
  Panel,
  ReactFlow,
  ReactFlowProvider,
  addEdge,
  applyNodeChanges,
  useEdgesState,
  useNodesState,
  useReactFlow,
  useViewport,
  type Connection,
  type Edge,
  type OnConnect,
  type OnConnectEnd,
  type OnNodesChange,
  type Viewport,
} from '@xyflow/react'
import '@xyflow/react/dist/style.css'
import './automation.css'
import { save as saveDialog } from '@tauri-apps/plugin-dialog'
import {
  AlertCircle,
  AlertTriangle,
  ArrowLeft,
  Download,
  LayoutGrid,
  Loader2,
  Maximize2,
  Minus,
  Play,
  Plus,
  Redo2,
  Square,
  Undo2,
  Workflow,
} from 'lucide-react'
import { api, isTauriRuntime } from '../../api/tauri'
import { Button, IconButton } from '../../components/Button'
import { Toggle } from '../../settings/public/controls'
import { useT, useLang } from '../../components/i18n'
import { useDocumentDark } from '../../theme/useDocumentDark'
import { getBotsSnapshotSync } from '../bots/botsStore'
import { WorkflowWorkbench } from './WorkflowWorkbench'
import { localizeValidationIssue, mergeValidationIssues, workflowIssues } from './workflowData'
import { ValidationContext } from './nodes/chrome'
import type { ValidationIssue, NodeOutput } from '../../api/automationContracts'
import { AddNodePicker } from './AddNodePicker'
import { automationApi } from './api'
import { NodeInspector } from './NodeInspector'
import { RunDetails } from './RunDetails'
import { RunStatusCapsule } from './RunStatusCapsule'
import { useAutomationRunState } from './useAutomationRunState'
import type { AutomationSaveStatus } from './automationDraftStore'
import {
  autoLayoutNodes,
  canConnect,
  connectNodes,
  createFlowNode,
  ensureNodeSpacing,
  flowEdgeFromConnection,
  nextNodePosition,
  nextTriggerPosition,
  pickAppendSource,
  pruneDanglingBranchEdges,
} from './graph'
import { SLOT_CATALOG, TRIGGER_CATALOG, type NodeCatalogEntry } from './nodeCatalog'
import {
  AGENT_SLOTS,
  connectSlotEdge,
  explodeInlineAgents,
  isSlotEdge,
  resolveSlotConnection,
  slotAttachPosition,
} from './agentModel'
import { ActionEdge } from './nodes/ActionEdge'
import {
  CanvasChromeContext,
  NodeRunStatusContext,
  type CanvasChrome,
} from './nodes/chrome'
import { FlowNode, type AutomationRfNode } from './nodes/FlowNode'
import {
  isAttachmentType,
  isTriggerType,
  branchHandles,
} from './nodeSemantics'
import type {
  AgentSlot,
  Automation,
  AutomationNodeType,
  FlowNode as FlowNodeModel,
} from '../../api/automationContracts'

export interface AutomationEditorSaveStatus {
  status: AutomationSaveStatus
  error: string
  remoteHint: string
  onRetry: () => void
}

const nodeTypes = {
  'trigger.manual': FlowNode,
  'trigger.schedule': FlowNode,
  'trigger.hotkey': FlowNode,
  'action.bot': FlowNode,
  'action.agent': FlowNode,
  'action.notify': FlowNode,
  'action.http': FlowNode,
  'action.set': FlowNode,
  'action.clipboard': FlowNode,
  'action.file': FlowNode,
  'action.command': FlowNode,
  'logic.if': FlowNode,
  'logic.switch': FlowNode,
  'logic.delay': FlowNode,
  'agent.runtime': FlowNode,
  'agent.context': FlowNode,
  'agent.tool': FlowNode,
  'agent.skill': FlowNode,
}

const edgeTypes = { action: ActionEdge }

const EDGE_MARKER = { type: MarkerType.ArrowClosed, width: 15, height: 15 }

/** 所有边都经这里补齐渲染属性（自定义边类型 + 箭头）；persist 时会被剥掉，不落盘。 */
function withEdgeChrome(edge: {
  id: string
  source: string
  target: string
  sourceHandle?: string | null
  targetHandle?: string | null
}): Edge {
  const slot = isSlotEdge(edge)
  return {
    id: edge.id,
    type: 'action',
    source: edge.source,
    target: edge.target,
    sourceHandle: edge.sourceHandle ?? undefined,
    targetHandle: edge.targetHandle ?? undefined,
    className: slot ? 'kv-automation-edge-slot' : undefined,
    data: slot ? { slot: true } : undefined,
    markerEnd: slot ? undefined : EDGE_MARKER,
    style: slot
      ? { strokeDasharray: '5 4', strokeWidth: 1.5 }
      : { strokeWidth: 1.75 },
  }
}

/** 加节点的来源意图：节点右侧 + / 拖线到空白（after），或连线中点的插入（edge）。 */
type AddIntent =
  | { kind: 'after', nodeId: string, handle?: string, at?: { x: number, y: number } }
  | { kind: 'edge', edgeId: string }

function toRfNodes(nodes: FlowNodeModel[]): AutomationRfNode[] {
  return ensureNodeSpacing(nodes).map((node) => ({
    id: node.id,
    type: node.type,
    position: node.position,
    data: node.data,
  }))
}

function toRfEdges(automation: Automation): Edge[] {
  return automation.edges.map(withEdgeChrome)
}

function persist(
  base: Automation,
  nodes: AutomationRfNode[],
  edges: Edge[],
  viewport: Viewport,
): Automation {
  return {
    ...base,
    nodes: nodes.map((node) => ({
      id: node.id,
      type: (node.type ?? 'action.notify') as AutomationNodeType,
      position: node.position,
      data: node.data,
    })),
    edges: edges.map((edge) => ({
      id: edge.id,
      source: edge.source,
      target: edge.target,
      sourceHandle: edge.sourceHandle,
      targetHandle: edge.targetHandle,
    })),
    viewport,
  }
}

function CanvasDock({
  hasNodes,
  sheetOpen,
  english,
  canUndo,
  canRedo,
  onUndo,
  onRedo,
  onTidyLayout,
}: {
  hasNodes: boolean
  sheetOpen: boolean
  english: boolean
  canUndo: boolean
  canRedo: boolean
  onUndo: () => void
  onRedo: () => void
  onTidyLayout: () => void
}) {
  const { zoomIn, zoomOut, zoomTo, fitView } = useReactFlow()
  const { zoom } = useViewport()
  const say = (zh: string, en: string) => (english ? en : zh)
  const fitPadding = sheetOpen
    ? { top: '72px' as const, bottom: '68px' as const, left: '48px' as const, right: '368px' as const }
    : 0.22
  return (
    <Panel position="bottom-left">
      <div className="kv-automation-canvas-dock" role="toolbar" aria-label={say('画布视图控制', 'Canvas view controls')}>
        <IconButton
          size="xs"
          variant="ghost"
          label={say('撤销 (⌘/Ctrl+Z)', 'Undo (Cmd/Ctrl+Z)')}
          disabled={!canUndo}
          onClick={onUndo}
        >
          <Undo2 size={13} strokeWidth={2} />
        </IconButton>
        <IconButton
          size="xs"
          variant="ghost"
          label={say('重做 (⌘/Ctrl+⇧+Z)', 'Redo (Cmd/Ctrl+Shift+Z)')}
          disabled={!canRedo}
          onClick={onRedo}
        >
          <Redo2 size={13} strokeWidth={2} />
        </IconButton>
        <span className="kv-automation-canvas-dock-rule" aria-hidden />
        <IconButton
          size="xs"
          variant="ghost"
          label={say('缩小', 'Zoom out')}
          onClick={() => void zoomOut({ duration: 180 })}
        >
          <Minus size={13} strokeWidth={2} />
        </IconButton>
        <button
          type="button"
          className="kv-automation-zoom-readout"
          title={say('重置为 100%', 'Reset zoom to 100%')}
          onClick={() => void zoomTo(1, { duration: 180 })}
        >
          {Math.round(zoom * 100)}%
        </button>
        <IconButton
          size="xs"
          variant="ghost"
          label={say('放大', 'Zoom in')}
          onClick={() => void zoomIn({ duration: 180 })}
        >
          <Plus size={13} strokeWidth={2} />
        </IconButton>
        <span className="kv-automation-canvas-dock-rule" aria-hidden />
        <IconButton
          size="xs"
          variant="ghost"
          label={say('适应画布', 'Fit view')}
          disabled={!hasNodes}
          onClick={() => void fitView({ padding: fitPadding, duration: 220, maxZoom: 1.1 })}
        >
          <Maximize2 size={12} strokeWidth={2} />
        </IconButton>
        <IconButton
          size="xs"
          variant="ghost"
          label={say('整理布局', 'Tidy layout')}
          disabled={!hasNodes}
          onClick={onTidyLayout}
        >
          <LayoutGrid size={13} strokeWidth={2} />
        </IconButton>
      </div>
    </Panel>
  )
}

function EditorInner({
  automation,
  onChange,
  onBack,
  onFlushSave,
  saveStatus,
  titlebarHost = null,
}: {
  automation: Automation
  onChange: (next: Automation) => void
  onBack: () => void
  onFlushSave: () => Promise<void>
  saveStatus?: AutomationEditorSaveStatus
  titlebarHost?: HTMLDivElement | null
}) {
  const t = useT()
  const dark = useDocumentDark()
  const english = useLang() === 'en'
  const say = (zh: string, en: string) => (english ? en : zh)
  const [nodes, setNodes] = useNodesState<AutomationRfNode>(toRfNodes(automation.nodes))
  const [edges, setEdges, onEdgesChange] = useEdgesState(toRfEdges(automation))
  const [selectedId, setSelectedId] = useState<string | null>(
    automation.nodes[0]?.id ?? null,
  )
  const [historyRunId, setHistoryRunId] = useState<string | null>(null)
  const [picker, setPicker] = useState<'trigger' | 'action' | null>(null)
  const [checksOpen, setChecksOpen] = useState(false)
  const [checksPos, setChecksPos] = useState<{ top: number; right: number }>({ top: 52, right: 16 })
  const checksRef = useRef<HTMLDivElement>(null)
  const checksPopoverRef = useRef<HTMLDivElement>(null)
  const { running, setRunning, runError, setRunError, nodeStatus, nodeOutput, runs, liveStartedAt, runData } = useAutomationRunState(automation.id)
  const latestAutomationRef = useRef(automation)
  latestAutomationRef.current = automation
  const localIssues = useMemo(
    () => workflowIssues(latestAutomationRef.current, english),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [automation.id, automation.nodes, automation.edges, english],
  )
  const [serverValidation, setServerValidation] = useState<{
    automationId: string
    issues: ValidationIssue[]
  }>({ automationId: automation.id, issues: [] })

  // 仅在节点或连线变更时触发后端校验，避免平移/缩放画布 viewport 反复发 IPC。
  useEffect(() => {
    let disposed = false
    if (!isTauriRuntime()) return
    const snapshot = latestAutomationRef.current
    const timer = window.setTimeout(() => {
      void automationApi.validate(snapshot).then((found) => {
        if (!disposed) {
          setServerValidation({
            automationId: snapshot.id,
            issues: found
              .filter((issue) => !snapshot.nodes.find((node) => node.id === issue.nodeId)?.data.disabled)
              .map((issue) => localizeValidationIssue(issue, english)),
          })
        }
      }).catch(() => {})
    }, 300)
    return () => { disposed = true; window.clearTimeout(timer) }
  }, [automation.id, automation.nodes, automation.edges, english])

  const issues = useMemo(() => {
    const serverIssues = serverValidation.automationId === automation.id
      ? serverValidation.issues
      : []
    return mergeValidationIssues(localIssues, serverIssues)
  }, [automation.id, localIssues, serverValidation])

  useEffect(() => {
    if (!checksOpen) return
    const updatePos = () => {
      const rect = checksRef.current?.getBoundingClientRect()
      if (!rect) return
      setChecksPos({
        top: rect.bottom + 8,
        right: Math.max(12, window.innerWidth - rect.right),
      })
    }
    updatePos()
    const onPointerDown = (event: MouseEvent) => {
      const target = event.target as Node
      if (checksRef.current?.contains(target) || checksPopoverRef.current?.contains(target)) return
      setChecksOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setChecksOpen(false)
    }
    window.addEventListener('mousedown', onPointerDown)
    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('resize', updatePos)
    return () => {
      window.removeEventListener('mousedown', onPointerDown)
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('resize', updatePos)
    }
  }, [checksOpen])

  const viewportRef = useRef<Viewport>(automation.viewport)
  const pendingAddRef = useRef<AddIntent | null>(null)
  const nodesRef = useRef(nodes)
  const edgesRef = useRef(edges)
  nodesRef.current = nodes
  edgesRef.current = edges
  const rf = useReactFlow()
  const { screenToFlowPosition } = rf

  const selected = useMemo((): FlowNodeModel | null => {
    const rfNode = nodes.find((node) => node.id === selectedId)
    if (!rfNode?.type) return null
    return {
      id: rfNode.id,
      type: rfNode.type as AutomationNodeType,
      position: rfNode.position,
      data: rfNode.data,
    }
  }, [nodes, selectedId])
  const hasTrigger = nodes.some((node) => isTriggerType(node.type ?? ''))

  useEffect(() => {
    const exploded = explodeInlineAgents(automation.nodes, automation.edges)
    const spaced = ensureNodeSpacing(exploded.nodes)
    if (!exploded.changed && spaced === exploded.nodes) return
    setNodes(toRfNodes(spaced))
    setEdges(exploded.edges.map(withEdgeChrome))
    onChange({ ...automation, nodes: spaced, edges: exploded.edges })
    // Only rewrite when this automation is first opened.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [automation.id])

  type GraphSnapshot = { nodes: FlowNodeModel[], edges: Automation['edges'] }
  const historyRef = useRef<{
    automationId: string
    past: GraphSnapshot[]
    future: GraphSnapshot[]
    lastPushAt: number
  }>({ automationId: automation.id, past: [], future: [], lastPushAt: 0 })
  const [historyMeta, setHistoryMeta] = useState({ canUndo: false, canRedo: false })

  useEffect(() => {
    if (historyRef.current.automationId === automation.id) return
    historyRef.current = { automationId: automation.id, past: [], future: [], lastPushAt: 0 }
    setHistoryMeta({ canUndo: false, canRedo: false })
  }, [automation.id])

  useEffect(() => {
    if (!isTauriRuntime() || typeof api.onHotkeyWarning !== 'function') return
    let unlisten: (() => void) | undefined
    let cancelled = false
    void api.onHotkeyWarning((raw) => {
      if (!cancelled && raw?.trim()) {
        void notifyError(raw)
      }
    }).then((fn) => {
      if (cancelled) fn()
      else unlisten = fn
    }).catch(() => {})
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [])

  const syncHistoryMeta = useCallback(() => {
    setHistoryMeta({
      canUndo: historyRef.current.past.length > 0,
      canRedo: historyRef.current.future.length > 0,
    })
  }, [])

  const commit = useCallback((
    nextNodes: AutomationRfNode[],
    nextEdges: Edge[],
    options?: { discrete?: boolean },
  ) => {
    const spaced = ensureNodeSpacing(nextNodes)
    const prev = latestAutomationRef.current
    const persisted = persist(automation, spaced, nextEdges, viewportRef.current)
    const changed = JSON.stringify(prev.nodes) !== JSON.stringify(persisted.nodes)
      || JSON.stringify(prev.edges) !== JSON.stringify(persisted.edges)
    if (changed) {
      const now = Date.now()
      const h = historyRef.current
      const coalesce = !options?.discrete && h.past.length > 0 && now - h.lastPushAt < 600
      if (!coalesce) {
        h.past.push({
          nodes: structuredClone(prev.nodes),
          edges: structuredClone(prev.edges),
        })
        if (h.past.length > 40) h.past.shift()
      }
      h.lastPushAt = now
      h.future = []
      syncHistoryMeta()
    }
    nodesRef.current = spaced
    edgesRef.current = nextEdges
    setNodes(spaced)
    onChange(persisted)
  }, [automation, onChange, setNodes, syncHistoryMeta])

  const undo = useCallback(() => {
    const h = historyRef.current
    const prevSnap = h.past.pop()
    if (!prevSnap) return
    const cur = latestAutomationRef.current
    h.future.push({
      nodes: structuredClone(cur.nodes),
      edges: structuredClone(cur.edges),
    })
    h.lastPushAt = 0
    const rfNodes = toRfNodes(prevSnap.nodes)
    const rfEdges = prevSnap.edges.map(withEdgeChrome)
    nodesRef.current = rfNodes
    edgesRef.current = rfEdges
    setNodes(rfNodes)
    setEdges(rfEdges)
    setSelectedId((sel) => (sel && rfNodes.some((n) => n.id === sel) ? sel : null))
    syncHistoryMeta()
    onChange({ ...cur, nodes: prevSnap.nodes, edges: prevSnap.edges, viewport: viewportRef.current })
  }, [onChange, setEdges, setNodes, syncHistoryMeta])

  const redo = useCallback(() => {
    const h = historyRef.current
    const nextSnap = h.future.pop()
    if (!nextSnap) return
    const cur = latestAutomationRef.current
    h.past.push({
      nodes: structuredClone(cur.nodes),
      edges: structuredClone(cur.edges),
    })
    h.lastPushAt = 0
    const rfNodes = toRfNodes(nextSnap.nodes)
    const rfEdges = nextSnap.edges.map(withEdgeChrome)
    nodesRef.current = rfNodes
    edgesRef.current = rfEdges
    setNodes(rfNodes)
    setEdges(rfEdges)
    setSelectedId((sel) => (sel && rfNodes.some((n) => n.id === sel) ? sel : null))
    syncHistoryMeta()
    onChange({ ...cur, nodes: nextSnap.nodes, edges: nextSnap.edges, viewport: viewportRef.current })
  }, [onChange, setEdges, setNodes, syncHistoryMeta])

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.altKey) return
      const target = event.target as HTMLElement | null
      if (
        target
        && (target.tagName === 'INPUT'
          || target.tagName === 'TEXTAREA'
          || target.tagName === 'SELECT'
          || target.isContentEditable)
      ) {
        return
      }
      const key = event.key.toLowerCase()
      if (key === 'z' && !event.shiftKey) {
        if (historyRef.current.past.length > 0) {
          event.preventDefault()
          undo()
        }
      } else if ((key === 'z' && event.shiftKey) || (key === 'y' && !event.shiftKey)) {
        if (historyRef.current.future.length > 0) {
          event.preventDefault()
          redo()
        }
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [redo, undo])

  const onNodesChange: OnNodesChange<AutomationRfNode> = useCallback((changes) => {
    const moving = new Set(changes.filter((change) => change.type === 'position').map((change) => change.id))
    const next = applyNodeChanges(changes, nodesRef.current)
    const spaced = moving.size ? ensureNodeSpacing(next, moving) : next
    nodesRef.current = spaced
    setNodes(spaced)
  }, [setNodes])

  const onConnect: OnConnect = useCallback((connection: Connection) => {
    if (!connection.source || !connection.target) return
    const currentNodes = nodesRef.current
    const currentEdges = edgesRef.current
    const model = persist(automation, currentNodes, currentEdges, viewportRef.current)
    const from = model.nodes.find((node) => node.id === connection.source)
    const slot = from ? resolveSlotConnection(from.type, connection.targetHandle) : null
    if (!canConnect(
      connection.source,
      connection.target,
      model.nodes,
      model.edges,
      connection.sourceHandle,
      slot ?? connection.targetHandle,
    )) {
      return
    }
    const edge = flowEdgeFromConnection(
      from?.type ?? '',
      connection.source,
      connection.target,
      connection.sourceHandle,
      connection.targetHandle,
    )
    const nextEdges = addEdge(withEdgeChrome(edge), currentEdges)
    setEdges(nextEdges)
    commit(currentNodes, nextEdges, { discrete: true })
  }, [automation, commit, setEdges])

  const isValidConnection = useCallback((connection: Edge | Connection) => {
    if (!connection.source || !connection.target) return false
    const model = persist(automation, nodes, edges, viewportRef.current)
    return canConnect(
      connection.source,
      connection.target,
      model.nodes,
      model.edges,
      connection.sourceHandle,
      connection.targetHandle,
    )
  }, [automation, edges, nodes])

  const focusNode = useCallback((nodeId: string) => {
    setHistoryRunId(null)
    setPicker(null)
    setSelectedId(nodeId)
    setNodes((current) => current.map((node) => ({ ...node, selected: node.id === nodeId })))
    void rf.fitView?.({
      nodes: [{ id: nodeId }],
      padding: { top: '80px', bottom: '80px', left: '60px', right: '368px' },
      duration: 240,
      maxZoom: 1.05,
    })
  }, [rf, setNodes])

  const tidyLayout = useCallback(() => {
    const nextNodes = autoLayoutNodes(nodesRef.current, edgesRef.current)
    commit(nextNodes, edgesRef.current, { discrete: true })
    const hasSide = Boolean(historyRunId || picker || selectedId)
    window.requestAnimationFrame(() => {
      void rf.fitView?.({
        padding: hasSide
          ? { top: '72px', bottom: '68px', left: '48px', right: '368px' }
          : 0.22,
        duration: 240,
        maxZoom: 1.1,
      })
    })
  }, [commit, historyRunId, picker, rf, selectedId])

  const buildInitialActionData = useCallback((
    entry: NodeCatalogEntry,
    upstreamNode: FlowNodeModel | undefined,
  ): FlowNodeModel['data'] => {
    const base = entry.defaultData(t)
    if (entry.type !== 'action.bot') return base
    const bots = getBotsSnapshotSync().bots
    const upstreamBotId = upstreamNode?.type === 'action.bot' ? upstreamNode.data.bot?.botId : undefined
    const picked = (upstreamBotId ? bots.find((b) => b.id !== upstreamBotId && !b.paused) : undefined)
      ?? bots.find((b) => !b.paused)
      ?? bots[0]
    const defaultPrompt = !upstreamNode || isTriggerType(upstreamNode.type)
      ? ''
      : upstreamNode.type === 'action.bot'
        ? (english
            ? 'Continue based on the upstream Bot output:\n\n{{output}}'
            : '请基于上一位数字员工的处理结果继续推进：\n\n{{output}}')
        : '{{output}}'
    return {
      ...base,
      label: picked?.name ?? base.label,
      bot: {
        botId: picked?.id ?? '',
        mode: 'inline',
        prompt: defaultPrompt,
        subject: '',
        newTopic: false,
      },
    }
  }, [english, t])

  const attachDefaultAgentSlots = useCallback((agentNode: FlowNodeModel) => {
    if (agentNode.type !== 'action.agent') return { slotNodes: [] as AutomationRfNode[], slotEdges: [] as Edge[] }
    const rtModel = createFlowNode(
      'agent.runtime',
      SLOT_CATALOG.runtime.defaultData(t),
      slotAttachPosition(agentNode.position, 'runtime', 0),
    )
    const ctxModel = createFlowNode(
      'agent.context',
      SLOT_CATALOG.context.defaultData(t),
      slotAttachPosition(agentNode.position, 'context', 0),
    )
    return {
      slotNodes: [rtModel, ctxModel].map((item) => ({
        id: item.id,
        type: item.type,
        position: item.position,
        data: item.data,
      })),
      slotEdges: [
        withEdgeChrome(connectSlotEdge(rtModel.id, agentNode.id, 'runtime')),
        withEdgeChrome(connectSlotEdge(ctxModel.id, agentNode.id, 'context')),
      ],
    }
  }, [t])

  const addFromCatalog = useCallback((entry: NodeCatalogEntry) => {
    const currentNodes = nodesRef.current
    const currentEdges = edgesRef.current
    const model = persist(automation, currentNodes, currentEdges, viewportRef.current)
    if (entry.kind === 'trigger') {
      if (model.nodes.some((node) => node.type === entry.type)) {
        setPicker(null)
        pendingAddRef.current = null
        return
      }
      const node = createFlowNode(entry.type, entry.defaultData(t), nextTriggerPosition(model.nodes))
      const nextNodes: AutomationRfNode[] = [...currentNodes, {
        id: node.id,
        type: node.type,
        position: node.position,
        data: node.data,
      }]
      setNodes(nextNodes)
      setEdges(currentEdges)
      setSelectedId(node.id)
      setPicker(null)
      pendingAddRef.current = null
      commit(nextNodes, currentEdges, { discrete: true })
      return
    }
    let intent = pendingAddRef.current
    pendingAddRef.current = null

    if (intent?.kind === 'edge') {
      const edgeId = intent.edgeId
      const splitEdge = model.edges.find((item) => item.id === edgeId)
      if (splitEdge) {
        const src = model.nodes.find((item) => item.id === splitEdge.source)
        const tgt = model.nodes.find((item) => item.id === splitEdge.target)
        const at = src && tgt
          ? { x: (src.position.x + tgt.position.x) / 2, y: (src.position.y + tgt.position.y) / 2 }
          : nextNodePosition(model.nodes)
        const node = createFlowNode(entry.type, buildInitialActionData(entry, src), at)
        const { slotNodes, slotEdges } = attachDefaultAgentSlots(node)
        const nextNodes: AutomationRfNode[] = [...currentNodes, {
          id: node.id,
          type: node.type,
          position: node.position,
          data: node.data,
        }, ...slotNodes]
        const kept = currentEdges.filter((item) => item.id !== splitEdge.id)
        const nextEdges: Edge[] = [
          ...kept,
          withEdgeChrome(connectNodes(splitEdge.source, node.id, splitEdge.sourceHandle)),
          withEdgeChrome(connectNodes(node.id, splitEdge.target, branchHandles(node.type, node.data)?.[0])),
          ...slotEdges,
        ]
        setNodes(nextNodes)
        setEdges(nextEdges)
        setSelectedId(node.id)
        setPicker(null)
        commit(nextNodes, nextEdges, { discrete: true })
        return
      }
      intent = null
    }

    if (!intent) {
      const tail = pickAppendSource(model.nodes, model.edges, selectedId)
      if (tail) intent = { kind: 'after', nodeId: tail.nodeId, handle: tail.handle }
    }

    const after = intent?.kind === 'after' ? intent : null
    const upstreamNode = after ? model.nodes.find((item) => item.id === after.nodeId) : undefined
    const node = createFlowNode(
      entry.type,
      buildInitialActionData(entry, upstreamNode),
      after?.at ?? nextNodePosition(model.nodes, after?.nodeId, after?.handle),
    )
    const { slotNodes, slotEdges } = attachDefaultAgentSlots(node)
    const nextNodes: AutomationRfNode[] = [...currentNodes, {
      id: node.id,
      type: node.type,
      position: node.position,
      data: node.data,
    }, ...slotNodes]
    let nextEdges = slotEdges.length ? [...currentEdges, ...slotEdges] : currentEdges
    if (after && canConnect(after.nodeId, node.id, [...model.nodes, node], model.edges, after.handle)) {
      nextEdges = [...nextEdges, withEdgeChrome(connectNodes(after.nodeId, node.id, after.handle))]
    }
    if (nextEdges !== currentEdges) setEdges(nextEdges)
    setNodes(nextNodes)
    setSelectedId(node.id)
    setPicker(null)
    commit(nextNodes, nextEdges, { discrete: true })
  }, [attachDefaultAgentSlots, automation, buildInitialActionData, commit, selectedId, setEdges, setNodes, t])

  const patchSelected = useCallback((next: FlowNodeModel) => {
    const nextNodes = nodesRef.current.map((node) =>
      node.id === next.id ? { ...node, data: next.data, type: next.type } : node,
    )
    const nextEdges = pruneDanglingBranchEdges(nextNodes, edgesRef.current)
    setNodes(nextNodes)
    if (nextEdges.length !== edgesRef.current.length) setEdges(nextEdges)
    commit(nextNodes, nextEdges)
  }, [commit, setEdges, setNodes])

  const deleteNode = useCallback((nodeId: string) => {
    const drop = new Set<string>([nodeId])
    const target = nodesRef.current.find((node) => node.id === nodeId)
    if (target?.type === 'action.agent') {
      for (const edge of edgesRef.current) {
        if (edge.target === nodeId && isSlotEdge(edge)) drop.add(edge.source)
      }
    }
    const nextNodes = nodesRef.current.filter((node) => !drop.has(node.id))
    const nextEdges = edgesRef.current.filter(
      (edge) => !drop.has(edge.source) && !drop.has(edge.target),
    )
    setNodes(nextNodes)
    setEdges(nextEdges)
    setSelectedId((current) => (current && drop.has(current) ? null : current))
    commit(nextNodes, nextEdges, { discrete: true })
  }, [commit, setEdges, setNodes])

  const toggleNodeDisabled = useCallback((nodeId: string) => {
    const nextNodes = nodesRef.current.map((node) =>
      node.id === nodeId
        ? { ...node, data: { ...node.data, disabled: !node.data.disabled } }
        : node,
    )
    setNodes(nextNodes)
    commit(nextNodes, edgesRef.current, { discrete: true })
  }, [commit, setNodes])

  const deleteEdge = useCallback((edgeId: string) => {
    const nextEdges = edgesRef.current.filter((edge) => edge.id !== edgeId)
    setEdges(nextEdges)
    commit(nodesRef.current, nextEdges, { discrete: true })
  }, [commit, setEdges])

  const startingRef = useRef(false)
  const runGraph = useCallback(async (untilNodeId?: string) => {
    if (!isTauriRuntime() || startingRef.current || running) return
    startingRef.current = true
    setRunError('')
    try {
      const problems = mergeValidationIssues(
        workflowIssues(automation, english),
        (await automationApi.validate(automation)).map((issue) => localizeValidationIssue(issue, english)),
      ).filter((issue) => issue.severity === 'error' && !automation.nodes.find((node) => node.id === issue.nodeId)?.data.disabled)
      if (problems.length) {
        if (problems[0].nodeId) focusNode(problems[0].nodeId)
        throw new Error(problems[0].message)
      }
      await onFlushSave()
      setRunning(true)
      await automationApi.run(automation.id, untilNodeId)
    } catch (err) {
      setRunning(false)
      setRunError(err instanceof Error ? err.message : String(err))
    } finally { startingRef.current = false }
  }, [automation, english, focusNode, onFlushSave, running, setRunError, setRunning])

  const testSelected = async (input: NodeOutput) => {
    if (!isTauriRuntime()) throw new Error(say('单节点测试需要在桌面应用中执行', 'Node tests require the desktop app'))
    if (!selected) return
    const problems = issues.filter((issue) => issue.nodeId === selected.id && issue.severity === 'error')
    if (problems.length) throw new Error(problems[0].message)
    await onFlushSave()
    setRunError('')
    setRunning(true)
    try { await automationApi.testNode(automation.id, selected.id, input) }
    catch (err) { setRunning(false); throw err }
  }

  const changeEnabled = (enabled: boolean) => {
    setRunError('')
    const problem = enabled ? issues.find((issue) => issue.severity === 'error') : undefined
    if (problem) {
      if (problem.nodeId) focusNode(problem.nodeId)
      setHistoryRunId(null)
      setPicker(null)
      setRunError(problem.message)
      return
    }
    onChange(persist({ ...automation, enabled }, nodesRef.current, edgesRef.current, viewportRef.current))
  }

  const cancelRun = useCallback(async () => {
    try {
      await automationApi.cancel(automation.id)
    } catch (err) {
      setRunError(err instanceof Error ? err.message : String(err))
    }
  }, [automation.id, setRunError])

  const addAgentSlot = useCallback((agentId: string, slot: AgentSlot) => {
    const agent = nodesRef.current.find((node) => node.id === agentId)
    if (!agent) return
    const model = persist(automation, nodesRef.current, edgesRef.current, viewportRef.current)
    const siblings = model.edges.filter((edge) =>
      edge.target === agentId && edge.targetHandle === slot
    ).length
    const entry = SLOT_CATALOG[slot]
    const node = createFlowNode(
      entry.type,
      entry.defaultData(t),
      slotAttachPosition(agent.position, slot, siblings),
    )
    if (!canConnect(node.id, agentId, [...model.nodes, node], model.edges, 'slot', slot)) return
    const nextNodes: AutomationRfNode[] = [...nodesRef.current, {
      id: node.id,
      type: node.type,
      position: node.position,
      data: node.data,
    }]
    const nextEdges = [...edgesRef.current, withEdgeChrome(connectSlotEdge(node.id, agentId, slot))]
    setNodes(nextNodes)
    setEdges(nextEdges)
    setSelectedId(node.id)
    commit(nextNodes, nextEdges, { discrete: true })
  }, [automation, commit, setEdges, setNodes, t])

  const canvasChrome = useMemo((): CanvasChrome => {
    const occupied = new Map<string, Set<string>>()
    const occupiedSlots = new Map<string, Set<AgentSlot>>()
    for (const edge of edges) {
      if (isSlotEdge(edge)) {
        const slots = occupiedSlots.get(edge.target) ?? new Set<AgentSlot>()
        if (AGENT_SLOTS.includes(edge.targetHandle as AgentSlot)) {
          slots.add(edge.targetHandle as AgentSlot)
        }
        occupiedSlots.set(edge.target, slots)
        continue
      }
      const handles = occupied.get(edge.source) ?? new Set<string>()
      handles.add(edge.sourceHandle ?? '')
      occupied.set(edge.source, handles)
    }
    return {
      occupied,
      occupiedSlots,
      running,
      onAddNext: (nodeId, sourceHandle) => {
        pendingAddRef.current = { kind: 'after', nodeId, handle: sourceHandle }
        setSelectedId(nodeId)
        setPicker('action')
      },
      onRunTo: (nodeId) => void runGraph(nodeId),
      onToggleDisabled: toggleNodeDisabled,
      onDeleteNode: deleteNode,
      onInsertOnEdge: (edgeId) => {
        pendingAddRef.current = { kind: 'edge', edgeId }
        setPicker('action')
      },
      onDeleteEdge: deleteEdge,
      onAddAgentSlot: addAgentSlot,
    }
  }, [addAgentSlot, deleteEdge, deleteNode, edges, runGraph, running, toggleNodeDisabled])

  const onConnectEnd: OnConnectEnd = useCallback((event, connectionState) => {
    if (connectionState.isValid) return
    if (connectionState.toNode) return
    const fromNode = connectionState.fromNode
    if (!fromNode || connectionState.fromHandle?.type !== 'source') return
    if (isAttachmentType(fromNode.type ?? '')) return
    const point = 'changedTouches' in event
      ? event.changedTouches[0]
      : event
    pendingAddRef.current = {
      kind: 'after',
      nodeId: fromNode.id,
      handle: connectionState.fromHandle?.id ?? undefined,
      at: screenToFlowPosition({ x: point.clientX, y: point.clientY }),
    }
    setSelectedId(fromNode.id)
    setPicker('action')
  }, [screenToFlowPosition])

  const exportJson = useCallback(async () => {
    if (!isTauriRuntime()) return
    try {
      await onFlushSave()
      const base = (automation.name.trim() || 'automation').replace(/[\\/:*?"<>|]/g, '-')
      const path = await saveDialog({
        defaultPath: `${base}.json`,
        filters: [{ name: 'JSON', extensions: ['json'] }],
      })
      if (!path) return
      await automationApi.exportToFile(automation.id, path)
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      void notifyError(`${t.chatAutomationExportFailed}${message}`)
    }
  }, [automation.id, automation.name, onFlushSave, t])

  const defaultViewport = useMemo(
    () => ({ x: automation.viewport.x, y: automation.viewport.y, zoom: automation.viewport.zoom || 1 }),
    [automation.viewport.x, automation.viewport.y, automation.viewport.zoom],
  )

  const openPicker = (kind: 'trigger' | 'action') => {
    setHistoryRunId(null)
    pendingAddRef.current = null
    setPicker((current) => (current === kind ? null : kind))
  }

  const closeSheet = useCallback(() => {
    pendingAddRef.current = null
    setPicker(null)
    setHistoryRunId(null)
    setSelectedId(null)
  }, [])

  const sheetOpen = Boolean(historyRunId || picker || selected)

  useEffect(() => {
    if (!sheetOpen) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return
      const target = event.target as HTMLElement | null
      if (target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)) return
      closeSheet()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [closeSheet, sheetOpen])

  const renderedEdges = useMemo(() => {
    if (!running) return edges
    return edges.map((edge) => {
      const flowing = nodeStatus[edge.source] === 'running' || nodeStatus[edge.target] === 'running'
      if (!flowing) return edge
      return {
        ...edge,
        className: [edge.className, 'is-flowing'].filter(Boolean).join(' '),
      }
    })
  }, [edges, nodeStatus, running])

  const showChecksButton = nodes.length > 0 && issues.length > 0
  const hasErrorIssue = issues.some((issue) => issue.severity === 'error')
  const saveLabel = saveStatus
    ? saveStatus.status === 'saved' ? say('已保存', 'Saved')
      : saveStatus.status === 'saving' ? say('正在保存…', 'Saving…')
      : saveStatus.status === 'pending' ? say('有未保存的修改', 'Unsaved changes')
      : say('保存失败 · 草稿已保留', 'Save failed · draft retained')
    : ''

  const dockedInTitlebar = Boolean(titlebarHost)

  const leftControls = (
    <>
      <Button variant="ghost" size="sm" onClick={onBack} data-tauri-drag-region="false">
        <ArrowLeft size={14} />
        {t.chatAutomationBack}
      </Button>
      <span className="kv-automation-pill-rule" aria-hidden />
      <div className="kv-automation-title-sizer-wrap" data-tauri-drag-region="false">
        <span className="kv-automation-title-sizer" aria-hidden>
          {automation.name || t.chatAutomationUntitled}
        </span>
        <input
          type="text"
          size={1}
          className="kv-automation-title-input"
          value={automation.name}
          placeholder={t.chatAutomationUntitled}
          aria-label={t.chatAutomationUntitled}
          data-tauri-drag-region="false"
          onChange={(event) =>
            onChange(persist(
              { ...automation, name: event.target.value },
              nodesRef.current,
              edgesRef.current,
              viewportRef.current,
            ))
          }
        />
      </div>
      {isTauriRuntime() && saveStatus ? (
        <div
          className={`kv-automation-save-status is-${saveStatus.status}`}
          role="status"
          aria-live="polite"
        >
          {saveStatus.status === 'saving' ? (
            <Loader2 size={11} strokeWidth={2.25} className="kv-automation-spin" aria-hidden />
          ) : (
            <span className="kv-automation-save-dot" aria-hidden />
          )}
          <span>{saveLabel}</span>
        </div>
      ) : null}
      {isTauriRuntime() && saveStatus?.status === 'error' ? (
        <Button size="sm" onClick={saveStatus.onRetry} data-tauri-drag-region="false">
          {say('重试保存', 'Retry save')}
        </Button>
      ) : null}
    </>
  )

  const rightControls = (
    <>
      {showChecksButton ? (
        <div ref={checksRef} className="kv-automation-checks-wrap" data-tauri-drag-region="false">
          <button
            type="button"
            className={`kv-automation-checks-trigger${hasErrorIssue ? ' has-error' : ''}`}
            aria-expanded={checksOpen}
            data-tauri-drag-region="false"
            onClick={() => setChecksOpen((open) => !open)}
          >
            {hasErrorIssue ? (
              <AlertCircle size={12} strokeWidth={2.2} aria-hidden />
            ) : (
              <AlertTriangle size={12} strokeWidth={2.2} aria-hidden />
            )}
            <span>{say('配置检查', 'Checks')} · {issues.length}</span>
          </button>
        </div>
      ) : null}

      <div className={`kv-automation-enable${automation.enabled ? ' is-on' : ''}`} data-tauri-drag-region="false">
        <Toggle
          checked={automation.enabled}
          onChange={(enabled) => void changeEnabled(enabled)}
          ariaLabel={t.chatAutomationEnabled}
        />
        <span>{automation.enabled ? t.chatAutomationEnabled : t.chatAutomationDisabled}</span>
      </div>

      <span className="kv-automation-pill-rule" aria-hidden />

      {running ? (
        <Button size="sm" variant="danger" onClick={() => void cancelRun()} data-tauri-drag-region="false">
          <Square size={13} />
          {t.chatAutomationStop}
        </Button>
      ) : (
        <Button
          size="sm"
          variant="primary"
          onClick={() => void runGraph()}
          disabled={!hasTrigger}
          data-tauri-drag-region="false"
        >
          <Play size={13} />
          {t.chatAutomationExecute}
        </Button>
      )}

      <Button
        size="sm"
        variant="ghost"
        onClick={() => openPicker(hasTrigger ? 'action' : 'trigger')}
        data-tauri-drag-region="false"
      >
        <Plus size={13} />
        {hasTrigger ? t.chatAutomationAddStep : t.chatAutomationAddTrigger}
      </Button>

      {isTauriRuntime() ? (
        <IconButton
          size="sm"
          variant="ghost"
          label={t.chatAutomationExport}
          onClick={() => void exportJson()}
          data-tauri-drag-region="false"
        >
          <Download size={14} />
        </IconButton>
      ) : null}
    </>
  )

  return (
    <div className={`kv-automation-editor${dockedInTitlebar ? ' is-titlebar-docked' : ''}`}>
      {titlebarHost ? createPortal(
        <div className="kv-automation-titlebar" data-tauri-drag-region>
          <div className="kv-automation-titlebar-group kv-automation-titlebar-left">
            {leftControls}
          </div>
          <div className="kv-automation-titlebar-drag" data-tauri-drag-region />
          <div className="kv-automation-titlebar-group kv-automation-titlebar-right">
            {rightControls}
          </div>
        </div>,
        titlebarHost,
      ) : null}

      {checksOpen && showChecksButton ? createPortal(
        <div
          ref={checksPopoverRef}
          className="kv-automation-checks-popover chat-motion-popover"
          style={{ top: checksPos.top, right: checksPos.right }}
          role="dialog"
          aria-label={say('配置检查', 'Configuration checks')}
        >
          <div className="kv-automation-checks-popover-head">
            <span>{say('配置检查', 'Configuration checks')}</span>
            <span className="kv-automation-node-pill">{issues.length}</span>
          </div>
          <div className="kv-automation-checks-popover-list custom-scrollbar">
            {issues.map((issue, index) => {
              const targetNode = automation.nodes.find((node) => node.id === issue.nodeId)
              return (
                <button
                  key={index}
                  type="button"
                  className="kv-automation-check-row"
                  data-severity={issue.severity}
                  onClick={() => {
                    if (issue.nodeId) focusNode(issue.nodeId)
                    setChecksOpen(false)
                  }}
                >
                  <span className="kv-automation-check-row-icon" aria-hidden>
                    {issue.severity === 'error' ? <AlertCircle size={13} /> : <AlertTriangle size={13} />}
                  </span>
                  <span className="kv-automation-check-row-body">
                    {targetNode ? (
                      <span className="kv-automation-check-row-node">{targetNode.data.label}</span>
                    ) : null}
                    <span className="kv-automation-check-row-msg">{issue.message}</span>
                  </span>
                </button>
              )
            })}
          </div>
        </div>,
        document.body,
      ) : null}

      <div className={`kv-automation-editor-body${sheetOpen ? ' has-side-open' : ''}`}>
        <div className="kv-automation-canvas">
          {!dockedInTitlebar ? (
            <header className="kv-automation-topbar-float">
              <div className="kv-automation-float-pill kv-automation-float-left">
                {leftControls}
              </div>
              <div className="kv-automation-float-pill kv-automation-float-right">
                {rightControls}
              </div>
            </header>
          ) : null}

          {saveStatus?.error || saveStatus?.remoteHint ? (
            <div className="kv-automation-banner-stack">
              {saveStatus?.error ? (
                <div role="alert" className="kv-automation-banner is-error">
                  <div className="kv-automation-banner-copy">
                    <AlertCircle size={14} aria-hidden />
                    <span>{saveStatus.error}</span>
                  </div>
                </div>
              ) : null}
              {saveStatus?.remoteHint ? (
                <div className="kv-automation-banner is-warning">
                  <div className="kv-automation-banner-copy">
                    <AlertTriangle size={14} aria-hidden />
                    <span>{saveStatus.remoteHint}</span>
                  </div>
                </div>
              ) : null}
            </div>
          ) : null}

          <CanvasChromeContext.Provider value={canvasChrome}>
          <ValidationContext.Provider value={issues}>
          <NodeRunStatusContext.Provider value={nodeStatus}>
            <ReactFlow
              nodes={nodes}
              edges={renderedEdges}
              nodeTypes={nodeTypes}
              edgeTypes={edgeTypes}
              onNodesChange={onNodesChange}
              onEdgesChange={onEdgesChange}
              onConnect={onConnect}
              onConnectEnd={onConnectEnd}
              isValidConnection={isValidConnection}
              onNodeClick={(_, node) => {
                setHistoryRunId(null)
                setSelectedId(node.id)
                setPicker(null)
                pendingAddRef.current = null
              }}
              onPaneClick={closeSheet}
              onNodeDragStop={() => commit(nodesRef.current, edgesRef.current, { discrete: true })}
              onNodesDelete={(deleted) => {
                const ids = new Set(deleted.map((node) => node.id))
                for (const node of deleted) {
                  if (node.type !== 'action.agent') continue
                  for (const edge of edgesRef.current) {
                    if (edge.target === node.id && isSlotEdge(edge)) ids.add(edge.source)
                  }
                }
                const nextNodes = nodesRef.current.filter((node) => !ids.has(node.id))
                const nextEdges = edgesRef.current.filter(
                  (edge) => !ids.has(edge.source) && !ids.has(edge.target),
                )
                setSelectedId((prev) => (prev && ids.has(prev) ? null : prev))
                setNodes(nextNodes)
                setEdges(nextEdges)
                commit(nextNodes, nextEdges, { discrete: true })
              }}
              onEdgesDelete={(deleted) => {
                const ids = new Set(deleted.map((edge) => edge.id))
                const nextEdges = edgesRef.current.filter((edge) => !ids.has(edge.id))
                setEdges(nextEdges)
                commit(nodesRef.current, nextEdges, { discrete: true })
              }}
              defaultViewport={defaultViewport}
              onMoveEnd={(_, viewport) => {
                viewportRef.current = viewport
                onChange(persist(automation, nodesRef.current, edgesRef.current, viewport))
              }}
              fitView={false}
              minZoom={0.45}
              maxZoom={1.6}
              snapToGrid
              snapGrid={[24, 24]}
              deleteKeyCode={['Backspace', 'Delete']}
              connectionLineType={ConnectionLineType.Bezier}
              defaultEdgeOptions={{
                type: 'action',
                style: { strokeWidth: 1.75 },
                markerEnd: EDGE_MARKER,
              }}
              edgesReconnectable={false}
              reconnectRadius={0}
              proOptions={{ hideAttribution: true }}
              colorMode={dark ? 'dark' : 'light'}
            >
              <Background variant={BackgroundVariant.Dots} gap={22} size={1.25} />
              <CanvasDock
                hasNodes={nodes.length > 0}
                sheetOpen={sheetOpen}
                english={english}
                canUndo={historyMeta.canUndo}
                canRedo={historyMeta.canRedo}
                onUndo={undo}
                onRedo={redo}
                onTidyLayout={tidyLayout}
              />
            </ReactFlow>
          </NodeRunStatusContext.Provider>
          </ValidationContext.Provider>
          </CanvasChromeContext.Provider>

          {nodes.length === 0 ? (
            <div className="kv-automation-empty">
              <div className="kv-automation-empty-stage chat-motion-fade-up">
                <span className="kv-automation-empty-emblem" aria-hidden>
                  <Workflow size={20} strokeWidth={1.75} />
                </span>
                <h2 className="kv-automation-empty-title">{t.chatAutomationEmptyCanvas}</h2>
                <p className="kv-automation-empty-sub">
                  {say(
                    '选择一个触发方式放到画布上，再串联 AI Agent、命令、HTTP 或分支节点。',
                    'Choose a trigger to place on the canvas, then chain Agent, Command, HTTP, or flow control steps.',
                  )}
                </p>
                <div className="kv-automation-empty-triggers">
                  {TRIGGER_CATALOG.map((entry) => {
                    const Icon = entry.icon
                    return (
                      <button
                        key={entry.type}
                        type="button"
                        className="kv-automation-empty-trigger"
                        onClick={() => addFromCatalog(entry)}
                      >
                        <span className="kv-automation-tone-badge kv-automation-picker-icon is-tone-trigger" aria-hidden>
                          <Icon size={16} strokeWidth={1.75} />
                        </span>
                        <span className="kv-automation-empty-trigger-title">{entry.label(t)}</span>
                        <span className="kv-automation-empty-trigger-hint">{entry.hint(t)}</span>
                      </button>
                    )
                  })}
                </div>
              </div>
            </div>
          ) : null}

          {runError && <ErrorNotice message={runError} />}

          <RunStatusCapsule
            running={running}
            runs={runs}
            error={runError}
            liveStartedAt={liveStartedAt}
            resetKey={automation.id}
            onOpenRun={(runId) => {
              setHistoryRunId(runId)
              setPicker(null)
            }}
          />

          {sheetOpen ? (
            <div className="kv-automation-side chat-motion-popover">
              {historyRunId ? (
                <RunDetails
                  key={historyRunId}
                  automation={automation}
                  runId={historyRunId}
                  onClose={() => setHistoryRunId(null)}
                  onLocate={focusNode}
                />
              ) : picker ? (
                <AddNodePicker
                  kind={picker}
                  presentTypes={nodes.map((node) => node.type ?? '')}
                  onPick={addFromCatalog}
                  onCancel={() => {
                    pendingAddRef.current = null
                    setPicker(null)
                  }}
                />
              ) : selected ? (
                <WorkflowWorkbench
                  key={selected.id}
                  graph={automation}
                  node={selected}
                  run={runData}
                  running={running}
                  issues={issues.filter((issue) => issue.nodeId === selected.id)}
                  onChange={patchSelected}
                  onTest={testSelected}
                  onClose={closeSheet}
                >
                  <NodeInspector
                    node={selected}
                    graph={automation}
                    onChange={(next) => {
                      setSelectedId(next.id)
                      patchSelected(next)
                    }}
                    onSelectNode={focusNode}
                    onAddAgentSlot={addAgentSlot}
                    onExecuteStep={() => void runGraph(selected.id)}
                    running={running}
                    lastOutput={nodeOutput[selected.id]}
                  />
                </WorkflowWorkbench>
              ) : null}
            </div>
          ) : null}
        </div>
      </div>
    </div>
  )
}

export function AutomationEditor(props: {
  automation: Automation
  onChange: (next: Automation) => void
  onBack: () => void
  onFlushSave: () => Promise<void>
  saveStatus?: AutomationEditorSaveStatus
  titlebarHost?: HTMLDivElement | null
}) {
  return (
    <ReactFlowProvider>
      <EditorInner {...props} />
    </ReactFlowProvider>
  )
}
