import { Link, createFileRoute } from '@tanstack/react-router'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  createCallRef,
  isBotAgent,
  isUncertainWriteError,
  reconcileTicketWrite,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  validateTargetNode,
  type BotAgent,
  type PendingTicketWrite,
} from '@vibeface/client/bots.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import {
  createTicket,
  listTickets,
  type TicketCreateInput,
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
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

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
  const { ready } = useDevice()
  const networkId = ready?.principal.network_id ?? null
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
  const [creating, setCreating] = useState(false)
  const [createError, setCreateError] = useState<string | null>(null)
  const [pendingCreate, setPendingCreate] = useState<PendingTicketWrite | null>(null)
  const [createdTicket, setCreatedTicket] = useState<TicketSummary | null>(null)

  const reqSeq = useRef(0)
  const activeNetworkRef = useRef<string | null>(networkId)
  activeNetworkRef.current = networkId
  const createInFlightRef = useRef(false)
  const reconcileInFlightRef = useRef(false)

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

  // Clear all network-scoped data and pending drafts/uncertain writes immediately on network switch.
  useEffect(() => {
    reqSeq.current += 1
    setTickets([])
    setNodes([])
    setError(null)
    setTargetNode('')
    setCreateError(null)
    setPendingCreate(null)
    setCreatedTicket(null)
    setShowCreate(false)
  }, [networkId])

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

  const agentOptions = useMemo(() => {
    const base = BOT_AGENTS.map((id: BotAgent) => ({ value: id, label: BOT_AGENT_LABELS[id] }))
    if (!isBotAgent(agent.trim())) {
      return [
        {
          value: UNSET_AGENT,
          label: agent.trim() ? `无效代理（${agent.trim()}），请重新选择` : '请选择执行代理',
        },
        ...base,
      ]
    }
    return base
  }, [agent])

  const nodeOptions = useMemo(() => {
    const activeNodes = nodes.filter((n) => !n.revoked)
    const items = [
      { value: UNSET_NODE, label: '请选择目标节点' },
      ...activeNodes.map((n) => ({
        value: n.device_id,
        label: `${n.name || n.device_id.slice(0, 10)}（${n.online ? '在线' : '离线'}）`,
      })),
    ]
    if (targetNode && !activeNodes.some((n) => n.device_id === targetNode)) {
      const revokedMatch = nodes.find((n) => n.device_id === targetNode && n.revoked)
      items.push({
        value: targetNode,
        label: revokedMatch
          ? `${revokedMatch.name || targetNode.slice(0, 12)}（已移除，请改选）`
          : `${targetNode.slice(0, 12)}…（未在当前节点列表）`,
      })
    }
    return items
  }, [nodes, targetNode])

  const resolvedTarget = useMemo(() => resolveTargetNode(targetNode, nodes), [targetNode, nodes])
  const targetCheck = useMemo(() => validateTargetNode(targetNode, nodes), [targetNode, nodes])
  const createBlocker = validateDispatchDraft(
    {
      title,
      prompt,
      cwd,
      target_node: targetNode || null,
      agent,
      model: model.trim() || null,
    },
    nodes,
  )

  const formLocked = creating || Boolean(pendingCreate?.uncertain) || Boolean(pendingCreate?.reconciling)

  async function handleReconcileCreate() {
    if (!ready || !pendingCreate?.uncertain || reconcileInFlightRef.current || createInFlightRef.current) return
    const startNetwork = ready.principal.network_id
    reconcileInFlightRef.current = true
    setPendingCreate((prev) => (prev ? { ...prev, reconciling: true } : prev))
    setCreateError(null)
    try {
      const [result, nodeList] = await Promise.all([
        reconcileTicketWrite(rpc, pendingCreate.callRef),
        listNodes(rpc),
      ])
      if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
      setNodes(nodeList)
      if (filter === 'all') {
        setTickets(result.tickets)
      } else {
        setTickets(result.tickets.filter((t) => t.state === filter))
      }
      setError(null)
      if (result.status === 'found') {
        setTitle('')
        setPrompt('')
        setModel('')
        setPendingCreate(null)
        setShowCreate(false)
        setCreatedTicket(result.ticket)
      } else {
        setPendingCreate((prev) =>
          prev
            ? {
                ...prev,
                reconciling: false,
                reconciled: true,
                error: '暂时没看到这张工单。重试会沿用原来的工单编号。',
              }
            : prev,
        )
      }
    } catch (err) {
      if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
      setPendingCreate((prev) =>
        prev
          ? {
              ...prev,
              reconciling: false,
              reconciled: false,
              error: `${botErrorMessage(err, '刷新状态')}暂时查不到结果，请稍后刷新。`,
            }
          : prev,
      )
    } finally {
      reconcileInFlightRef.current = false
    }
  }

  async function onCreate(event: React.FormEvent) {
    event.preventDefault()
    if (!ready || createInFlightRef.current || reconcileInFlightRef.current || creating) return

    if (pendingCreate?.uncertain && !pendingCreate.reconciled) {
      setCreateError('请先刷新，查看工单是否已创建。')
      return
    }
    if (!pendingCreate?.uncertain && createBlocker) {
      setCreateError(createBlocker)
      return
    }

    const startNetwork = ready.principal.network_id
    createInFlightRef.current = true
    setCreating(true)
    setCreateError(null)

    const prepared: PendingTicketWrite = pendingCreate?.uncertain
      ? pendingCreate
      : (() => {
          const callRef = createCallRef()
          const payload: TicketCreateInput = {
            title: title.trim(),
            prompt: prompt.trim(),
            cwd: cwd.trim(),
            target_node: targetNode.trim(),
            agent: agent.trim(),
            ...(model.trim() ? { model: model.trim() } : {}),
            call_ref: callRef,
          }
          return {
            payload,
            callRef,
            uncertain: false,
            reconciled: false,
            reconciling: false,
            error: null,
          }
        })()

    try {
      const created = await createTicket(rpc, prepared.payload)
      if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
      setTitle('')
      setPrompt('')
      setModel('')
      setPendingCreate(null)
      setShowCreate(false)
      setCreatedTicket(created)
      await refresh(true)
    } catch (err) {
      if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
      const uncertain = isUncertainWriteError(err)
      if (uncertain) {
        setPendingCreate({
          ...prepared,
          uncertain: true,
          reconciled: false,
          reconciling: false,
          error: `${botErrorMessage(err, '创建工单')}请先刷新，查看工单是否已创建。`,
        })
        setCreateError(null)
      } else {
        setPendingCreate(null)
        setCreateError(botErrorMessage(err, '创建工单'))
      }
    } finally {
      createInFlightRef.current = false
      setCreating(false)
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
            onClick={() => setShowCreate((v) => (pendingCreate?.uncertain ? true : !v))}
          >
            <Plus className="h-4 w-4" />
            {pendingCreate?.uncertain ? '查看派发进度' : showCreate ? '收起新建' : '新建工单'}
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

      {showCreate || pendingCreate?.uncertain ? (
        <Card title="派发独立工单" description="明确指定目标节点、代理与执行目录，不依赖任何 Bot。">
          <form className="flex flex-col gap-3" onSubmit={(e) => void onCreate(e)}>
            {pendingCreate?.uncertain && pendingCreate.error ? (
              <Alert tone="danger" title="派发结果尚未确认">
                <div className="flex flex-col gap-2">
                  <span>{pendingCreate.error}</span>
                  <div className="flex flex-wrap gap-2">
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => void handleReconcileCreate()}
                      disabled={pendingCreate.reconciling || creating}
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${pendingCreate.reconciling ? 'animate-spin' : ''}`} />
                      {pendingCreate.reconciling ? '正在检查…' : '刷新状态'}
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
              value={title}
              onChange={(e) => {
                if (formLocked) return
                setCreateError(null)
                setTitle(e.target.value)
              }}
              disabled={formLocked}
              required
            />

            <div className="grid gap-3 md:grid-cols-2">
              <div className="flex flex-col gap-1.5">
                <Select
                  label="目标节点"
                  options={nodeOptions}
                  value={targetNode || UNSET_NODE}
                  onValueChange={(next) => {
                    if (formLocked) return
                    setCreateError(null)
                    setTargetNode(next === UNSET_NODE ? '' : next)
                  }}
                  disabled={formLocked}
                />
                {targetCheck.needsNodeRefresh ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
                    <span>{targetCheck.error}</span>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => void refresh()}
                      disabled={loading || formLocked}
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
                value={isBotAgent(agent.trim()) ? agent.trim() : UNSET_AGENT}
                onValueChange={(next) => {
                  if (formLocked || next === UNSET_AGENT) return
                  setCreateError(null)
                  setAgent(next)
                }}
                disabled={formLocked}
              />
            </div>

            <div className="grid gap-3 md:grid-cols-2">
              <Input
                label="工作目录（绝对路径）"
                placeholder="/Users/name/project 或 C:\\work\\project"
                value={cwd}
                onChange={(e) => {
                  if (formLocked) return
                  setCreateError(null)
                  setCwd(e.target.value)
                }}
                disabled={formLocked}
                required
              />
              <Input
                label="模型（可选，留空用节点默认）"
                value={model}
                onChange={(e) => {
                  if (formLocked) return
                  setCreateError(null)
                  setModel(e.target.value)
                }}
                disabled={formLocked}
              />
            </div>

            <Textarea
              label="任务说明"
              value={prompt}
              onChange={(e) => {
                if (formLocked) return
                setCreateError(null)
                setPrompt(e.target.value)
              }}
              rows={4}
              disabled={formLocked}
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
              · 代理：<span className="font-medium text-foreground">{agent || '未选择'}</span> · 目录：
              <span className="font-mono text-foreground">{cwd || '未填写'}</span>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs text-secondary">
                {pendingCreate?.uncertain
                  ? pendingCreate.reconciled
                    ? '暂时没看到这张工单，重试时会沿用原来的内容和编号。'
                    : '内容已保留，请先刷新状态。'
                  : createBlocker ?? ''}
              </span>
              <div className="flex justify-end gap-2">
                {!pendingCreate?.uncertain ? (
                  <Button
                    type="button"
                    variant="secondary"
                    onClick={() => setShowCreate(false)}
                    disabled={creating}
                  >
                    取消
                  </Button>
                ) : null}
                <Button
                  type="submit"
                  disabled={
                    creating ||
                    Boolean(pendingCreate?.reconciling) ||
                    (pendingCreate?.uncertain ? !pendingCreate.reconciled : Boolean(createBlocker))
                  }
                >
                  {creating ? '派发中…' : pendingCreate?.uncertain ? '重试派发' : '创建并派发'}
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
