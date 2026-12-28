import { Link, createFileRoute } from '@tanstack/react-router'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  isBotAgent,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  validateTargetNode,
  type BotAgent,
} from '@vibeface/client/bots.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import {
  IDLE_TICKET_SUBMISSION,
  canExplicitReconcile,
  canManualResubmit,
  createTicketScope,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  ticketSubmissionStore,
  toTicketSubmissionConnection,
} from '@vibeface/client/ticket-submission.ts'
import {
  listTickets,
  type TicketState,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { EmptyState } from '@vibeface/uiarc/empty-state/empty-state.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { Select } from '@vibeface/uiarc/select/select.tsx'
import { Skeleton } from '@vibeface/uiarc/skeleton/skeleton.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ArrowUpRight, ListChecks, Plus, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'

export const Route = createFileRoute('/_app/tickets/')({ component: TicketsPage })

const UNSET_NODE = '__unset__'
const UNSET_AGENT = '__invalid_agent__'

const FILTER_OPTIONS = [
  { value: 'all', label: '全部' },
  { value: 'open', label: '进行中' },
  { value: 'finished', label: '已完成' },
  { value: 'cancelled', label: '已取消' },
]

function TicketsPage() {
  const { ready, displayScope } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const activeNetworkId = networkId ?? displayScope?.network_id ?? null
  const [filter, setFilter] = useState<'all' | TicketState>('all')
  const [tickets, setTickets] = useState<TicketSummary[]>([])
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [showCreate, setShowCreate] = useState(false)

  const [title, setTitle] = useState('')
  const [prompt, setPrompt] = useState('')
  const [cwd, setCwd] = useState('')
  const [targetNode, setTargetNode] = useState('')
  const [agent, setAgent] = useState<string>('codex')
  const [model, setModel] = useState('')
  const [createError, setCreateError] = useState<string | null>(null)
  const [createdTicket, setCreatedTicket] = useState<TicketSummary | null>(null)

  const reqSeq = useRef(0)
  const activeNetworkRef = useRef<string | null>(activeNetworkId)
  activeNetworkRef.current = activeNetworkId

  const submissionScope = useMemo(
    () => (activeNetworkId ? createTicketScope(activeNetworkId) : null),
    [activeNetworkId],
  )
  const submissionConnection = useMemo(() => toTicketSubmissionConnection(ready), [ready])
  const submission = useSyncExternalStore(
    ticketSubmissionStore.subscribe,
    () => ticketSubmissionStore.getEntry(submissionScope),
    () => IDLE_TICKET_SUBMISSION,
  )

  useEffect(() => {
    ticketSubmissionStore.syncConnection(submissionConnection)
  }, [submissionConnection])

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const refresh = useCallback(
    async (background = false) => {
      if (!ready) return
      const current = ++reqSeq.current
      const startNetwork = ready.principal.network_id
      if (!background) {
        setLoading(true)
        setError(null)
      }
      try {
        const [list, nodeList] = await Promise.all([
          listTickets(rpc, { state: filter === 'all' ? undefined : filter, limit: 100 }),
          listNodes(rpc),
        ])
        if (current !== reqSeq.current || activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
        setTickets(list)
        setNodes(nodeList)
        setError(null)
      } catch (err) {
        if (current !== reqSeq.current || activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
        setError(botErrorMessage(err, background ? '刷新工单列表' : '加载工单'))
      } finally {
        if (current === reqSeq.current) setLoading(false)
      }
    },
    [ready, rpc, filter],
  )

  // Clear network-scoped view state when switching networks (preserves guarded session submission per network).
  useEffect(() => {
    reqSeq.current += 1
    setTickets([])
    setLoading(false)
    setTitle('')
    setPrompt('')
    setCwd('')
    setModel('')
    setAgent('codex')
    setNodes([])
    setError(null)
    setTargetNode('')
    setCreateError(null)
    setCreatedTicket(null)
    setShowCreate(false)
  }, [activeNetworkId])

  useEffect(() => {
    if (!ready) return
    void refresh()
    let timer: ReturnType<typeof setTimeout> | null = null
    const stop = ready.subscribe((event) => {
      if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records') {
        if (timer) return
        timer = setTimeout(() => {
          timer = null
          void refresh(true)
        }, 250)
      }
    })
    return () => {
      stop()
      if (timer) clearTimeout(timer)
    }
  }, [ready, refresh])

  const frozenRequest = submission.kind !== 'idle' ? submission.request : null
  const displayTitle = frozenRequest ? frozenRequest.title : title
  const displayPrompt = frozenRequest ? frozenRequest.prompt : prompt
  const displayCwd = frozenRequest ? frozenRequest.cwd : cwd
  const displayTargetNode = frozenRequest ? frozenRequest.target_node : targetNode
  const displayAgent = frozenRequest ? frozenRequest.agent : agent
  const displayModel = frozenRequest ? (frozenRequest.model ?? '') : model

  const guarded = isTicketSubmissionGuarded(submission)
  const creating = submission.kind === 'submitting'
  const reconciling = submission.kind === 'uncertain' && submission.phase === 'reconciling'
  const submissionBusy = isTicketSubmissionBusy(submission)
  const canReconcile = canExplicitReconcile(submission, submissionConnection)
  const canResubmit = canManualResubmit(submission, submissionConnection)

  const agentOptions = useMemo(() => {
    const base = BOT_AGENTS.map((id: BotAgent) => ({ value: id, label: BOT_AGENT_LABELS[id] }))
    if (!isBotAgent(displayAgent.trim())) {
      return [
        {
          value: UNSET_AGENT,
          label: displayAgent.trim() ? `无效代理（${displayAgent.trim()}），请重新选择` : '请选择执行代理',
        },
        ...base,
      ]
    }
    return base
  }, [displayAgent])

  const nodeOptions = useMemo(() => {
    const activeNodes = nodes.filter((n) => !n.revoked)
    const items = [
      { value: UNSET_NODE, label: '请选择目标节点' },
      ...activeNodes.map((n) => ({
        value: n.device_id,
        label: `${n.name || n.device_id.slice(0, 10)}（${n.online ? '在线' : '离线'}）`,
      })),
    ]
    if (displayTargetNode && !activeNodes.some((n) => n.device_id === displayTargetNode)) {
      const revokedMatch = nodes.find((n) => n.device_id === displayTargetNode && n.revoked)
      items.push({
        value: displayTargetNode,
        label: revokedMatch
          ? `${revokedMatch.name || displayTargetNode.slice(0, 12)}（已移除，请改选）`
          : `${displayTargetNode.slice(0, 12)}…（未在当前节点列表）`,
      })
    }
    return items
  }, [nodes, displayTargetNode])

  const resolvedTarget = useMemo(() => resolveTargetNode(displayTargetNode, nodes), [displayTargetNode, nodes])
  const targetCheck = useMemo(() => validateTargetNode(displayTargetNode, nodes), [displayTargetNode, nodes])
  const createBlocker = validateDispatchDraft(
    {
      title: displayTitle,
      prompt: displayPrompt,
      cwd: displayCwd,
      target_node: displayTargetNode || null,
      agent: displayAgent,
      model: displayModel.trim() || null,
    },
    nodes,
  )

  async function handleReconcileCreate() {
    if (!ready || !submissionScope || !submissionConnection || !canReconcile) return
    const startNetwork = ready.principal.network_id
    setCreateError(null)
    const result = await ticketSubmissionStore.reconcile(submissionScope, submissionConnection)
    if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
    if (result.outcome === 'found') {
      setTitle('')
      setPrompt('')
      setModel('')
      setCreateError(null)
      setShowCreate(false)
      setCreatedTicket(result.ticket)
      void refresh(true)
    } else if (result.outcome === 'not_found') {
      void refresh(true)
    }
  }

  async function onCreate(event: React.FormEvent) {
    event.preventDefault()
    if (!ready || !submissionScope || !submissionConnection) {
      setCreateError('当前离线，连上设备后再派发。')
      return
    }
    if (submissionBusy) return

    if (submission.kind === 'uncertain' && !canResubmit) {
      setCreateError('请先刷新状态，查看工单是否已创建。')
      return
    }
    if (submission.kind === 'idle' && createBlocker) {
      setCreateError(createBlocker)
      return
    }

    const startNetwork = ready.principal.network_id
    setCreateError(null)

    const result = await ticketSubmissionStore.submit(
      submissionScope,
      submissionConnection,
      submission.kind === 'idle'
        ? {
            title: title.trim(),
            prompt: prompt.trim(),
            cwd: cwd.trim(),
            target_node: targetNode.trim(),
            agent: agent.trim(),
            ...(model.trim() ? { model: model.trim() } : {}),
          }
        : null,
      { actionLabel: '创建工单' },
    )
    if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
    if (result.outcome === 'created') {
      setTitle('')
      setPrompt('')
      setModel('')
      setCreateError(null)
      setShowCreate(false)
      setCreatedTicket(result.ticket)
      await refresh(true)
    } else if (result.outcome === 'rejected' || result.outcome === 'blocked') {
      setCreateError(result.error)
    } else if (result.outcome === 'uncertain') {
      setCreateError(null)
    }
  }

  const createdStatus = createdTicket ? ticketStatusBadge(createdTicket) : null

  return (
    <div className="flex flex-col gap-5">
      <header className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h1 className="text-xl font-medium text-foreground">工单中心</h1>
          <p className="mt-1 text-sm text-secondary">
            查看全部共享工单，也可以无需 Bot 直接指定节点派发独立工单。
          </p>
        </div>
        <div className="flex items-center gap-2">
          <Button variant="secondary" size="sm" onClick={() => void refresh()} disabled={loading}>
            <RefreshCw className={`h-4 w-4 ${loading ? 'animate-spin' : ''}`} />
            刷新
          </Button>
          <Button
            size="sm"
            onClick={() => setShowCreate((v) => (guarded ? true : !v))}
          >
            <Plus className="h-4 w-4" />
            {guarded ? '查看派发进度' : showCreate ? '收起新建' : '新建工单'}
          </Button>
        </div>
      </header>

      {error ? (
        <Alert tone="danger" title={tickets.length > 0 ? '刷新失败' : '加载失败'}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span>{error}</span>
            <Button type="button" variant="secondary" size="sm" onClick={() => void refresh()}>
              重试刷新
            </Button>
          </div>
        </Alert>
      ) : null}

      {createdTicket && createdStatus ? (
        <Alert tone="success" title="工单已派发" onDismiss={() => setCreatedTicket(null)}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium text-foreground">{createdTicket.title}</span>
              <Badge tone={createdStatus.tone} size="sm">
                {createdStatus.label}
              </Badge>
            </div>
            <Link to="/tickets/$ticketId" params={{ ticketId: createdTicket.ticket_id }}>
              <Button type="button" variant="secondary" size="sm">
                查看工单详情
                <ArrowUpRight className="h-3.5 w-3.5" />
              </Button>
            </Link>
          </div>
        </Alert>
      ) : null}

      <SegmentedControl
        label="工单筛选"
        options={FILTER_OPTIONS}
        value={filter}
        onValueChange={(v) => setFilter(v as 'all' | TicketState)}
      />

      {showCreate || guarded ? (
        <Card title="派发独立工单" description="明确指定目标节点、代理与执行目录，不依赖任何 Bot。">
          <form className="flex flex-col gap-3" onSubmit={(e) => void onCreate(e)}>
            {submission.kind === 'uncertain' ? (
              <Alert tone="danger" title="派发结果尚未确认">
                <div className="flex flex-col gap-2">
                  <span>{submission.message}</span>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => void handleReconcileCreate()}
                      disabled={!canReconcile || submissionBusy}
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${reconciling ? 'animate-spin' : ''}`} />
                      {reconciling ? '正在检查…' : '刷新状态'}
                    </Button>
                  </div>
                </div>
              </Alert>
            ) : null}

            {createError ? (
              <Alert tone="danger" title="派发未完成" onDismiss={() => setCreateError(null)}>
                {createError}
              </Alert>
            ) : null}

            <Input
              label="标题"
              value={displayTitle}
              onChange={(e) => {
                if (guarded) return
                setCreateError(null)
                setTitle(e.target.value)
              }}
              disabled={guarded}
              required
            />

            <div className="grid gap-3 md:grid-cols-2">
              <div className="flex flex-col gap-1.5">
                <Select
                  label="目标节点"
                  options={nodeOptions}
                  value={displayTargetNode || UNSET_NODE}
                  onValueChange={(next) => {
                    if (guarded) return
                    setCreateError(null)
                    setTargetNode(next === UNSET_NODE ? '' : next)
                  }}
                  disabled={guarded}
                />
                {!guarded && targetCheck.needsNodeRefresh ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
                    <span>{targetCheck.error}</span>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => void refresh()}
                      disabled={loading || guarded}
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
                      刷新节点列表
                    </Button>
                  </div>
                ) : null}
              </div>
              <Select
                label="执行代理"
                options={agentOptions}
                value={isBotAgent(displayAgent.trim()) ? displayAgent.trim() : UNSET_AGENT}
                onValueChange={(next) => {
                  if (guarded || next === UNSET_AGENT) return
                  setCreateError(null)
                  setAgent(next)
                }}
                disabled={guarded}
              />
            </div>

            <div className="grid gap-3 md:grid-cols-2">
              <Input
                label="工作目录（绝对路径）"
                placeholder="/Users/name/project 或 C:\\work\\project"
                value={displayCwd}
                onChange={(e) => {
                  if (guarded) return
                  setCreateError(null)
                  setCwd(e.target.value)
                }}
                disabled={guarded}
                required
              />
              <Input
                label="模型（可选，留空用节点默认）"
                value={displayModel}
                onChange={(e) => {
                  if (guarded) return
                  setCreateError(null)
                  setModel(e.target.value)
                }}
                disabled={guarded}
              />
            </div>

            <Textarea
              label="任务说明"
              value={displayPrompt}
              onChange={(e) => {
                if (guarded) return
                setCreateError(null)
                setPrompt(e.target.value)
              }}
              rows={4}
              disabled={guarded}
              required
            />

            <div className="rounded-control border border-border bg-surface-muted px-3 py-2 text-xs text-secondary">
              目标确认：
              <span className="font-medium text-foreground">
                {resolvedTarget.kind === 'matched'
                  ? `${resolvedTarget.label}（${resolvedTarget.node.revoked ? '已移除' : resolvedTarget.node.online ? '在线' : '离线'}）`
                  : resolvedTarget.kind === 'unknown'
                    ? `${resolvedTarget.label}（不在当前节点列表）`
                    : '未选择节点'}
              </span>{' '}
              · 代理：<span className="font-medium text-foreground">{displayAgent || '未选择'}</span> · 目录：
              <span className="font-mono text-foreground">{displayCwd || '未填写'}</span>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs text-secondary">
                {creating
                  ? '正在向目标节点派发工单，内容和目标节点已锁定。'
                  : submission.kind === 'uncertain'
                    ? submission.phase === 'ready_to_resubmit'
                      ? '暂时没看到这张工单，重试时会沿用原来的内容、目标节点和编号。'
                      : '内容和目标节点已锁定，请先刷新状态。'
                    : createBlocker ?? ''}
              </span>
              <div className="flex justify-end gap-2">
                {!guarded ? (
                  <Button
                    type="button"
                    variant="secondary"
                    onClick={() => setShowCreate(false)}
                    disabled={submissionBusy}
                  >
                    取消
                  </Button>
                ) : null}
                <Button
                  type="submit"
                  disabled={
                    !ready ||
                    submissionBusy ||
                    (submission.kind === 'uncertain' ? !canResubmit : Boolean(createBlocker))
                  }
                >
                  {creating ? '派发中…' : submission.kind === 'uncertain' ? '重试派发' : '创建并派发'}
                </Button>
              </div>
            </div>
          </form>
        </Card>
      ) : null}

      {loading && tickets.length === 0 ? (
        <div className="flex flex-col gap-3">
          <Skeleton label="正在加载工单" lines={2} />
          <Skeleton label="正在加载工单" lines={2} />
        </div>
      ) : tickets.length === 0 ? (
        <EmptyState
          title="暂无工单"
          description="点击右上角新建独立工单，或在 Bot 对话中确认派发任务。"
          icon={<ListChecks className="h-5 w-5" />}
        />
      ) : (
        <div className="flex flex-col gap-3">
          {tickets.map((ticket) => {
            const status = ticketStatusBadge(ticket)
            const target = resolveTargetNode(ticket.target_node, nodes)
            return (
              <Link
                key={ticket.ticket_id}
                to="/tickets/$ticketId"
                params={{ ticketId: ticket.ticket_id }}
                className="block"
              >
                <Card
                  title={ticket.title}
                  description={`${ticket.agent} · 节点 ${target.kind === 'matched' ? target.label : ticket.target_node.slice(0, 10)} · ${ticket.cwd}`}
                  action={<Badge tone={status.tone}>{status.label}</Badge>}
                />
              </Link>
            )
          })}
        </div>
      )}
    </div>
  )
}
