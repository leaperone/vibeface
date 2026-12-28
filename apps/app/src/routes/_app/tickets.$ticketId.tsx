import { Link, createFileRoute } from '@tanstack/react-router'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  buildRetryTicketInput,
  createCallRef,
  isBotAgent,
  isTicketTerminal,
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
  cancelTicket,
  createTicket,
  getTicket,
  getTicketLogs,
  type TicketDetail,
  type TicketLogsResponse,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Card } from '@vibeface/uiarc/card/card.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Select } from '@vibeface/uiarc/select/select.tsx'
import { Skeleton } from '@vibeface/uiarc/skeleton/skeleton.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ArrowLeft, ArrowUpRight, RefreshCw, RotateCcw, ScrollText, Square } from 'lucide-react'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

export const Route = createFileRoute('/_app/tickets/$ticketId')({ component: TicketDetailPage })

const UNSET_NODE = '__unset__'
const UNSET_AGENT = '__invalid_agent__'

function TicketDetailPage() {
  const { ticketId } = Route.useParams()
  const { ready } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const scopeKey = `${networkId ?? 'offline'}:${ticketId}`

  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [loading, setLoading] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)

  // Manual retry state (only available after known terminal state with explicit confirmation & reconciliation).
  const [retryOpen, setRetryOpen] = useState(false)
  const [retryTitle, setRetryTitle] = useState('')
  const [retryPrompt, setRetryPrompt] = useState('')
  const [retryCwd, setRetryCwd] = useState('')
  const [retryTargetNode, setRetryTargetNode] = useState('')
  const [retryAgent, setRetryAgent] = useState('')
  const [retryModel, setRetryModel] = useState('')
  const [pendingRetry, setPendingRetry] = useState<PendingTicketWrite | null>(null)
  const [retryError, setRetryError] = useState<string | null>(null)
  const [retriedTicket, setRetriedTicket] = useState<TicketSummary | null>(null)

  const reqSeq = useRef(0)
  const activeScopeRef = useRef(scopeKey)
  activeScopeRef.current = scopeKey
  const actionInFlightRef = useRef(false)
  const reconcileInFlightRef = useRef(false)

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const load = useCallback(
    async (background = false) => {
      if (!ready) return
      const current = ++reqSeq.current
      const startScope = `${ready.principal.network_id}:${ticketId}`
      if (!background) {
        setLoading(true)
        setError(null)
      }
      try {
        const [ticket, nodeList] = await Promise.all([getTicket(rpc, ticketId), listNodes(rpc)])
        if (current !== reqSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
        setDetail(ticket)
        setNodes(nodeList)
        setError(null)
      } catch (err) {
        if (current !== reqSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
        setError(botErrorMessage(err, background ? '刷新工单详情' : '读取工单详情'))
      } finally {
        if (current === reqSeq.current) setLoading(false)
      }
    },
    [ready, rpc, ticketId],
  )

  useEffect(() => {
    setNodes([])
  }, [networkId])

  useEffect(() => {
    reqSeq.current += 1
    setDetail(null)
    setLogs(null)
    setError(null)
    setRetryOpen(false)
    setPendingRetry(null)
    setRetryError(null)
    setRetriedTicket(null)
    if (!ready) return
    void load()
    let timer: ReturnType<typeof setTimeout> | null = null
    const stop = ready.subscribe((event) => {
      if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records') {
        if (timer) return
        timer = setTimeout(() => {
          timer = null
          void load(true)
        }, 250)
      }
    })
    return () => {
      stop()
      if (timer) clearTimeout(timer)
    }
  }, [ready, load, scopeKey])

  function openRetryConfirmation() {
    if (!detail || !isTicketTerminal(detail)) return
    if (pendingRetry?.uncertain) {
      setRetryOpen(true)
      return
    }
    setRetryTitle(detail.title)
    setRetryPrompt(detail.prompt)
    setRetryCwd(detail.cwd)
    setRetryTargetNode(detail.target_node)
    setRetryAgent(detail.agent)
    setRetryModel(detail.model ?? '')
    setRetryError(null)
    setRetryOpen(true)
  }

  async function onLoadLogs() {
    if (!ready || actionInFlightRef.current || busy) return
    const startScope = scopeKey
    actionInFlightRef.current = true
    setBusy(true)
    setError(null)
    try {
      const fetched = await getTicketLogs(rpc, ticketId, { tail: true })
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setLogs(fetched)
    } catch (err) {
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setError(botErrorMessage(err, '拉取执行日志'))
    } finally {
      actionInFlightRef.current = false
      setBusy(false)
    }
  }

  async function onCancel() {
    if (!ready || actionInFlightRef.current || busy || detail?.state !== 'open') return
    const startScope = scopeKey
    actionInFlightRef.current = true
    setBusy(true)
    setError(null)
    try {
      const updated = await cancelTicket(rpc, ticketId, 'cancelled from web')
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setDetail(updated)
    } catch (err) {
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setError(botErrorMessage(err, '取消工单'))
    } finally {
      actionInFlightRef.current = false
      setBusy(false)
    }
  }

  const agentOptions = useMemo(() => {
    const base = BOT_AGENTS.map((id: BotAgent) => ({ value: id, label: BOT_AGENT_LABELS[id] }))
    if (!isBotAgent(retryAgent.trim())) {
      return [
        {
          value: UNSET_AGENT,
          label: retryAgent.trim() ? `无效代理（${retryAgent.trim()}），请重新选择` : '请选择执行代理',
        },
        ...base,
      ]
    }
    return base
  }, [retryAgent])

  const nodeOptions = useMemo(() => {
    const activeNodes = nodes.filter((n) => !n.revoked)
    const items = [
      { value: UNSET_NODE, label: '请选择目标节点' },
      ...activeNodes.map((n) => ({
        value: n.device_id,
        label: `${n.name || n.device_id.slice(0, 10)}（${n.online ? '在线' : '离线'}）`,
      })),
    ]
    if (retryTargetNode && !activeNodes.some((n) => n.device_id === retryTargetNode)) {
      const revokedMatch = nodes.find((n) => n.device_id === retryTargetNode && n.revoked)
      items.push({
        value: retryTargetNode,
        label: revokedMatch
          ? `${revokedMatch.name || retryTargetNode.slice(0, 12)}（已移除，请改选）`
          : `${retryTargetNode.slice(0, 12)}…（未在当前节点列表）`,
      })
    }
    return items
  }, [nodes, retryTargetNode])

  const retryTargetCheck = useMemo(() => validateTargetNode(retryTargetNode, nodes), [retryTargetNode, nodes])
  const retryBlocker = validateDispatchDraft(
    {
      title: retryTitle,
      prompt: retryPrompt,
      cwd: retryCwd,
      target_node: retryTargetNode || null,
      agent: retryAgent,
      model: retryModel.trim() || null,
    },
    nodes,
  )

  const retryFormLocked = busy || Boolean(pendingRetry?.uncertain) || Boolean(pendingRetry?.reconciling)

  async function handleReconcileRetry() {
    if (!ready || !pendingRetry?.uncertain || reconcileInFlightRef.current || actionInFlightRef.current) return
    const startScope = scopeKey
    reconcileInFlightRef.current = true
    setPendingRetry((prev) => (prev ? { ...prev, reconciling: true } : prev))
    setRetryError(null)
    try {
      const [result, nodeList] = await Promise.all([
        reconcileTicketWrite(rpc, pendingRetry.callRef),
        listNodes(rpc),
      ])
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setNodes(nodeList)
      if (result.status === 'found') {
        setPendingRetry(null)
        setRetryOpen(false)
        setRetriedTicket(result.ticket)
      } else {
        setPendingRetry((prev) =>
          prev
            ? {
                ...prev,
                reconciling: false,
                reconciled: true,
                error: '暂时没看到新工单。重试会沿用原来的工单编号。',
              }
            : prev,
        )
      }
    } catch (err) {
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setPendingRetry((prev) =>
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

  async function onConfirmRetry(event: React.FormEvent) {
    event.preventDefault()
    if (!ready || !detail || !isTicketTerminal(detail) || actionInFlightRef.current || reconcileInFlightRef.current || busy) {
      return
    }
    if (pendingRetry?.uncertain && !pendingRetry.reconciled) {
      setRetryError('请先刷新，查看工单是否已创建。')
      return
    }
    if (!pendingRetry?.uncertain && retryBlocker) {
      setRetryError(retryBlocker)
      return
    }

    const startScope = scopeKey
    actionInFlightRef.current = true
    setBusy(true)
    setRetryError(null)

    const prepared: PendingTicketWrite = pendingRetry?.uncertain
      ? pendingRetry
      : (() => {
          const callRef = createCallRef()
          const payload = buildRetryTicketInput(
            detail,
            {
              title: retryTitle,
              prompt: retryPrompt,
              cwd: retryCwd,
              target_node: retryTargetNode,
              agent: retryAgent,
              model: retryModel.trim() || undefined,
            },
            callRef,
          )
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
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setPendingRetry(null)
      setRetryOpen(false)
      setRetriedTicket(created)
    } catch (err) {
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      const uncertain = isUncertainWriteError(err)
      if (uncertain) {
        setPendingRetry({
          ...prepared,
          uncertain: true,
          reconciled: false,
          reconciling: false,
          error: `${botErrorMessage(err, '创建重试工单')}请先刷新，查看工单是否已创建。`,
        })
        setRetryError(null)
      } else {
        setPendingRetry(null)
        setRetryError(botErrorMessage(err, '创建重试工单'))
      }
    } finally {
      actionInFlightRef.current = false
      setBusy(false)
    }
  }

  const status = detail ? ticketStatusBadge(detail) : null
  const resolvedNode = detail ? resolveTargetNode(detail.target_node, nodes) : null
  const terminal = isTicketTerminal(detail)
  const retriedStatus = retriedTicket ? ticketStatusBadge(retriedTicket) : null

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Link to="/tickets" className="inline-flex items-center gap-1 text-sm font-medium text-secondary hover:text-foreground">
          <ArrowLeft className="h-4 w-4" />
          返回工单中心
        </Link>
        <div className="flex flex-wrap gap-2">
          <Button variant="ghost" size="sm" onClick={() => void load()} disabled={loading || busy}>
            <RefreshCw className={`h-4 w-4 ${loading ? 'animate-spin' : ''}`} />
            刷新
          </Button>
          <Button variant="secondary" size="sm" onClick={() => void onLoadLogs()} disabled={busy || !detail}>
            <ScrollText className="h-4 w-4" />
            拉取日志
          </Button>
          {detail?.state === 'open' ? (
            <Button variant="danger" size="sm" onClick={() => void onCancel()} disabled={busy}>
              <Square className="h-4 w-4" />
              取消工单
            </Button>
          ) : null}
          {terminal ? (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => (retryOpen && !pendingRetry?.uncertain ? setRetryOpen(false) : openRetryConfirmation())}
              disabled={busy}
            >
              <RotateCcw className="h-4 w-4" />
              {pendingRetry?.uncertain ? '查看重试进度' : '重新派发'}
            </Button>
          ) : null}
        </div>
      </div>

      {error ? (
        <Alert tone="danger" title={detail ? '刷新失败' : '加载失败'}>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span>{error}</span>
            <Button type="button" variant="secondary" size="sm" onClick={() => void load()}>
              重试刷新
            </Button>
          </div>
        </Alert>
      ) : null}

      {retriedTicket && retriedStatus ? (
        <Alert tone="success" title="已派发新的重试工单">
          <div className="flex flex-col gap-2">
            <div className="flex flex-wrap items-center gap-2">
              <span className="font-medium text-foreground">{retriedTicket.title}</span>
              <Badge tone={retriedStatus.tone} size="sm">
                {retriedStatus.label}
              </Badge>
            </div>
            <span className="break-all text-xs text-secondary">
              新工单：{retriedTicket.ticket_id.slice(0, 16)}… · {retriedTicket.agent} · {retriedTicket.cwd}
            </span>
            <div className="flex flex-wrap gap-2">
              <Link to="/tickets/$ticketId" params={{ ticketId: retriedTicket.ticket_id }}>
                <Button type="button" variant="secondary" size="sm">
                  打开新工单
                  <ArrowUpRight className="h-3.5 w-3.5" />
                </Button>
              </Link>
            </div>
          </div>
        </Alert>
      ) : null}

      {loading && !detail ? (
        <Skeleton label="正在读取工单" lines={4} />
      ) : detail && status ? (
        <>
          <Card
            title={detail.title}
            description={`节点：${resolvedNode?.kind === 'matched' ? resolvedNode.label : detail.target_node} · 代理：${detail.agent}${detail.model ? ` (${detail.model})` : ''} · 目录：${detail.cwd}`}
            action={<Badge tone={status.tone}>{status.label}</Badge>}
          >
            <div className="flex flex-col gap-3 text-sm">
              <div>
                <p className="mb-1 text-xs text-secondary">任务说明</p>
                <pre className="overflow-x-auto whitespace-pre-wrap break-words font-mono text-xs text-foreground">
                  {detail.prompt}
                </pre>
              </div>
              {detail.result_text ? (
                <div>
                  <p className="mb-1 text-xs text-secondary">执行结果</p>
                  <pre className="overflow-x-auto whitespace-pre-wrap break-words font-mono text-xs text-foreground">
                    {detail.result_text}
                  </pre>
                </div>
              ) : null}
              {detail.failure_reason ? (
                <Alert tone="danger" title="失败说明">
                  <span className="break-words">{detail.failure_reason}</span>
                </Alert>
              ) : null}
              {detail.cancel_reason ? (
                <Alert tone="warning" title="取消说明">
                  <span className="break-words">{detail.cancel_reason}</span>
                </Alert>
              ) : null}
            </div>
          </Card>

          {terminal && (retryOpen || pendingRetry?.uncertain) ? (
            <Card title="确认重新派发" description="将创建一张全新工单，原工单记录保持不变。">
              <form className="flex flex-col gap-3" onSubmit={(e) => void onConfirmRetry(e)}>
                {pendingRetry?.uncertain && pendingRetry.error ? (
                  <Alert tone="danger" title="派发结果尚未确认">
                    <div className="flex flex-col gap-2">
                      <span>{pendingRetry.error}</span>
                      <div className="flex flex-wrap gap-2">
                        <Button
                          type="button"
                          variant="secondary"
                          size="sm"
                          onClick={() => void handleReconcileRetry()}
                          disabled={pendingRetry.reconciling || busy}
                        >
                          <RefreshCw className={`h-3.5 w-3.5 ${pendingRetry.reconciling ? 'animate-spin' : ''}`} />
                          {pendingRetry.reconciling ? '正在检查…' : '刷新状态'}
                        </Button>
                      </div>
                    </div>
                  </Alert>
                ) : null}

                {retryError ? (
                  <Alert tone="danger" title="派发未完成" onDismiss={() => setRetryError(null)}>
                    {retryError}
                  </Alert>
                ) : null}

                <Input
                  label="标题"
                  value={retryTitle}
                  onChange={(e) => {
                    if (retryFormLocked) return
                    setRetryError(null)
                    setRetryTitle(e.target.value)
                  }}
                  disabled={retryFormLocked}
                  required
                />
                <div className="grid gap-3 md:grid-cols-2">
                  <div className="flex flex-col gap-1.5">
                    <Select
                      label="目标节点"
                      options={nodeOptions}
                      value={retryTargetNode || UNSET_NODE}
                      onValueChange={(next) => {
                        if (retryFormLocked) return
                        setRetryError(null)
                        setRetryTargetNode(next === UNSET_NODE ? '' : next)
                      }}
                      disabled={retryFormLocked}
                    />
                    {retryTargetCheck.needsNodeRefresh ? (
                      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
                        <span>{retryTargetCheck.error}</span>
                        <Button
                          type="button"
                          variant="ghost"
                          size="sm"
                          onClick={() => void load()}
                          disabled={loading || retryFormLocked}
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
                    value={isBotAgent(retryAgent.trim()) ? retryAgent.trim() : UNSET_AGENT}
                    onValueChange={(next) => {
                      if (retryFormLocked || next === UNSET_AGENT) return
                      setRetryError(null)
                      setRetryAgent(next)
                    }}
                    disabled={retryFormLocked}
                  />
                </div>
                <div className="grid gap-3 md:grid-cols-2">
                  <Input
                    label="工作目录（绝对路径）"
                    placeholder="/Users/name/project 或 C:\\work\\project"
                    value={retryCwd}
                    onChange={(e) => {
                      if (retryFormLocked) return
                      setRetryError(null)
                      setRetryCwd(e.target.value)
                    }}
                    disabled={retryFormLocked}
                    required
                  />
                  <Input
                    label="模型（可选）"
                    value={retryModel}
                    onChange={(e) => {
                      if (retryFormLocked) return
                      setRetryError(null)
                      setRetryModel(e.target.value)
                    }}
                    disabled={retryFormLocked}
                  />
                </div>
                <Textarea
                  label="任务说明"
                  value={retryPrompt}
                  onChange={(e) => {
                    if (retryFormLocked) return
                    setRetryError(null)
                    setRetryPrompt(e.target.value)
                  }}
                  rows={4}
                  disabled={retryFormLocked}
                  required
                />
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="text-xs text-secondary">
                    {pendingRetry?.uncertain
                      ? pendingRetry.reconciled
                        ? '暂时没看到这张工单，重试时会沿用原来的内容和编号。'
                        : '内容已保留，请先刷新状态。'
                      : retryBlocker ?? ''}
                  </span>
                  <div className="flex justify-end gap-2">
                    {!pendingRetry?.uncertain ? (
                      <Button type="button" variant="secondary" onClick={() => setRetryOpen(false)} disabled={busy}>
                        取消
                      </Button>
                    ) : null}
                    <Button
                      type="submit"
                      disabled={
                        busy ||
                        Boolean(pendingRetry?.reconciling) ||
                        (pendingRetry?.uncertain ? !pendingRetry.reconciled : Boolean(retryBlocker))
                      }
                    >
                      {busy ? '派发中…' : pendingRetry?.uncertain ? '重试派发' : '确认派发新工单'}
                    </Button>
                  </div>
                </div>
              </form>
            </Card>
          ) : null}

          {logs ? (
            <Card
              title="执行节点日志"
              description={`共 ${logs.total_bytes} 字节${logs.truncated ? '（已截断）' : ''}`}
            >
              <pre className="max-h-96 overflow-auto whitespace-pre-wrap break-words font-mono text-xs text-foreground">
                {logs.lines.length === 0
                  ? '（暂无日志输出）'
                  : logs.lines.map((line) => `[${line.stream}] ${line.text}`).join('\n')}
              </pre>
            </Card>
          ) : null}
        </>
      ) : null}
    </div>
  )
}
