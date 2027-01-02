import { Link, createFileRoute } from '@tanstack/react-router'
import { changeAgent, changeTarget } from '@vibeface/client/execution-target.ts'
import {
  botErrorMessage,
  buildRetryTicketInput,
  isBotAgent,
  isTicketTerminal,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  validateTargetNode,
} from '@vibeface/client/bots.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import {
  IDLE_TICKET_SUBMISSION,
  UNSET_TICKET_AGENT,
  UNSET_TICKET_NODE,
  canExplicitReconcile,
  canManualResubmit,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  ticketAgentSelectOptions,
  ticketCopy,
  ticketNodeSelectOptions,
  ticketRetryScope,
  ticketSubmissionStore,
  toTicketSubmissionConnection,
} from '@vibeface/client/ticket-submission.ts'
import {
  TICKET_SYNC_GRACE_MS,
  awaitTicket,
  cancelTicket,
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
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'

export const Route = createFileRoute('/_app/tickets/$ticketId')({ component: TicketDetailPage })

function TicketDetailPage() {
  const { ticketId } = Route.useParams()
  const { ready, displayScope } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const activeNetworkId = networkId ?? displayScope?.network_id ?? null
  const scopeKey = `${activeNetworkId ?? 'offline'}:${ticketId}`

  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [loading, setLoading] = useState(false)
  const [syncing, setSyncing] = useState(false)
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
  const [retryError, setRetryError] = useState<string | null>(null)
  const [retriedTicket, setRetriedTicket] = useState<TicketSummary | null>(null)

  const reqSeq = useRef(0)
  const actionSeq = useRef(0)
  const activeScopeRef = useRef(scopeKey)
  activeScopeRef.current = scopeKey
  const hasDetailRef = useRef(false)
  hasDetailRef.current = Boolean(detail)
  const syncUntil = useRef(0)

  const submissionScope = useMemo(
    () => (activeNetworkId ? ticketRetryScope(activeNetworkId, ticketId) : null),
    [activeNetworkId, ticketId],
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
        if (!syncUntil.current) syncUntil.current = Date.now() + TICKET_SYNC_GRACE_MS
        const [ticket, nodeList] = await Promise.all([
          awaitTicket(rpc, ticketId, {
            until: hasDetailRef.current ? 0 : syncUntil.current,
            current: () => current === reqSeq.current && ready.isCurrent(),
            onWait: () => setSyncing(true),
          }),
          listNodes(rpc),
        ])
        if (current !== reqSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
        setDetail(ticket)
        setNodes(nodeList)
        setError(null)
      } catch (err) {
        if (current !== reqSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
        setError(botErrorMessage(err, background ? '刷新工单详情' : '读取工单详情'))
      } finally {
        if (current === reqSeq.current) {
          setLoading(false)
          setSyncing(false)
        }
      }
    },
    [ready, rpc, ticketId],
  )

  useEffect(() => {
    setNodes([])
  }, [activeNetworkId])

  useEffect(() => {
    reqSeq.current += 1
    actionSeq.current += 1
    syncUntil.current = 0
    setSyncing(false)
    setDetail(null)
    setLogs(null)
    setError(null)
    setBusy(false)
    setRetryOpen(false)
    setRetryError(null)
    setRetriedTicket(null)
  }, [scopeKey])

  useEffect(() => {
    if (!ready) return
    void load(hasDetailRef.current)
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
      reqSeq.current += 1
      setLoading(false)
      setSyncing(false)
      if (timer) clearTimeout(timer)
    }
  }, [ready, load])

  const guarded = isTicketSubmissionGuarded(submission)
  const retrying = submission.kind === 'submitting'
  const reconciling = submission.kind === 'uncertain' && submission.phase === 'reconciling'
  const submissionBusy = isTicketSubmissionBusy(submission)
  const canReconcile = canExplicitReconcile(submission, submissionConnection)
  const canResubmit = canManualResubmit(submission, submissionConnection)
  const frozenRequest = submission.kind !== 'idle' ? submission.request : null

  const displayRetryTitle = frozenRequest ? frozenRequest.title : retryTitle
  const displayRetryPrompt = frozenRequest ? frozenRequest.prompt : retryPrompt
  const displayRetryCwd = frozenRequest ? frozenRequest.cwd : retryCwd
  const displayRetryTargetNode = frozenRequest ? frozenRequest.target_node : retryTargetNode
  const displayRetryAgent = frozenRequest ? frozenRequest.agent : retryAgent
  const displayRetryModel = frozenRequest ? (frozenRequest.model ?? '') : retryModel

  function openRetryConfirmation() {
    if (guarded) {
      setRetryOpen(true)
      return
    }
    if (!detail || !isTicketTerminal(detail)) return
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
    if (!ready || busy) return
    const startScope = `${ready.principal.network_id}:${ticketId}`
    const seq = ++actionSeq.current
    setBusy(true)
    setError(null)
    try {
      const fetched = await getTicketLogs(rpc, ticketId, { tail: true })
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setLogs(fetched)
    } catch (err) {
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setError(botErrorMessage(err, '拉取执行日志'))
    } finally {
      if (seq === actionSeq.current) setBusy(false)
    }
  }

  async function onCancel() {
    if (!ready || busy || detail?.state !== 'open') return
    const startScope = `${ready.principal.network_id}:${ticketId}`
    const seq = ++actionSeq.current
    setBusy(true)
    setError(null)
    try {
      const updated = await cancelTicket(rpc, ticketId, 'cancelled from web')
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setDetail(updated)
    } catch (err) {
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setError(botErrorMessage(err, '取消工单'))
    } finally {
      if (seq === actionSeq.current) setBusy(false)
    }
  }

  const agentOptions = useMemo(() => ticketAgentSelectOptions(displayRetryAgent), [displayRetryAgent])
  const nodeOptions = useMemo(
    () => ticketNodeSelectOptions(nodes, displayRetryTargetNode),
    [nodes, displayRetryTargetNode],
  )

  const retryTargetCheck = useMemo(() => validateTargetNode(displayRetryTargetNode, nodes), [displayRetryTargetNode, nodes])
  const retryBlocker = validateDispatchDraft(
    {
      title: displayRetryTitle,
      prompt: displayRetryPrompt,
      cwd: displayRetryCwd,
      target_node: displayRetryTargetNode || null,
      agent: displayRetryAgent,
      model: displayRetryModel.trim() || null,
    },
    nodes,
  )

  const retryFormLocked = busy || guarded

  async function handleReconcileRetry() {
    if (!ready || !submissionScope || !submissionConnection || !canReconcile || busy) return
    const startScope = `${ready.principal.network_id}:${ticketId}`
    setRetryError(null)
    const result = await ticketSubmissionStore.reconcile(submissionScope, submissionConnection)
    if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
    if (result.outcome === 'found') {
      setRetryError(null)
      setRetryOpen(false)
      setRetriedTicket(result.ticket)
      void load(true)
    } else if (result.outcome === 'not_found') {
      void load(true)
    }
  }

  async function onConfirmRetry(event: React.FormEvent) {
    event.preventDefault()
    if (!ready || !submissionScope || !submissionConnection) {
      setRetryError(ticketCopy.offlineSubmit)
      return
    }
    if (busy || submissionBusy) return

    if (submission.kind === 'uncertain') {
      if (!canResubmit) {
        setRetryError(ticketCopy.needReconcile)
        return
      }
    } else {
      if (!detail || !isTicketTerminal(detail)) return
      if (retryBlocker) {
        setRetryError(retryBlocker)
        return
      }
    }

    const startScope = `${ready.principal.network_id}:${ticketId}`
    setRetryError(null)

    let initialInput = null
    if (submission.kind === 'idle' && detail) {
      try {
        initialInput = buildRetryTicketInput(detail, {
          title: retryTitle,
          prompt: retryPrompt,
          cwd: retryCwd,
          target_node: retryTargetNode,
          agent: retryAgent,
          model: retryModel.trim(),
        })
      } catch (err) {
        setRetryError(botErrorMessage(err, '创建重试工单'))
        return
      }
    }

    const result = await ticketSubmissionStore.submit(
      submissionScope,
      submissionConnection,
      initialInput,
      { actionLabel: '创建重试工单' },
    )
    if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
    if (result.outcome === 'created') {
      setRetryError(null)
      setRetryOpen(false)
      setRetriedTicket(result.ticket)
    } else if (result.outcome === 'rejected' || result.outcome === 'blocked') {
      setRetryError(result.error)
    } else if (result.outcome === 'uncertain') {
      setRetryError(null)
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
          {terminal || guarded ? (
            <Button
              variant="secondary"
              size="sm"
              onClick={() => (retryOpen && !guarded ? setRetryOpen(false) : openRetryConfirmation())}
              disabled={busy || submissionBusy}
            >
              <RotateCcw className="h-4 w-4" />
              {guarded ? ticketCopy.viewRetryProgress : ticketCopy.retryAgain}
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

      {(loading || syncing) && !detail ? (
        <div className="flex flex-col gap-2">
          {syncing ? <p role="status" className="text-sm text-secondary">{ticketCopy.syncingTicket}</p> : null}
          <Skeleton label="正在读取工单" lines={4} />
        </div>
      ) : detail && status ? (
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
      ) : null}

      {(terminal && retryOpen) || guarded ? (
            <Card title="确认重新派发" description="将创建一张全新工单，原工单记录保持不变。">
              <form className="flex flex-col gap-3" onSubmit={(e) => void onConfirmRetry(e)}>
                {submission.kind === 'uncertain' ? (
                  <Alert tone="danger" title="派发结果尚未确认">
                    <div className="flex flex-col gap-2">
                      <span>{submission.message}</span>
                      <div className="flex flex-wrap gap-2">
                        <Button
                          type="button"
                          variant="secondary"
                          size="sm"
                          onClick={() => void handleReconcileRetry()}
                          disabled={!canReconcile || busy || submissionBusy}
                        >
                          <RefreshCw className={`h-3.5 w-3.5 ${reconciling ? 'animate-spin' : ''}`} />
                          {reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}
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
                  value={displayRetryTitle}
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
                      value={displayRetryTargetNode || UNSET_TICKET_NODE}
                      onValueChange={(next) => {
                        if (retryFormLocked) return
                        setRetryError(null)
                        const updated = changeTarget(
                          { target_node: retryTargetNode || null, cwd: retryCwd, agent: retryAgent, model: retryModel },
                          next === UNSET_TICKET_NODE ? null : next,
                          nodes,
                        )
                        setRetryTargetNode(updated.target_node ?? '')
                        setRetryCwd(updated.cwd)
                        setRetryAgent(updated.agent)
                        setRetryModel(updated.model ?? '')
                      }}
                      disabled={retryFormLocked}
                    />
                    {!retryFormLocked && retryTargetCheck.needsNodeRefresh ? (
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
                    value={isBotAgent(displayRetryAgent.trim()) ? displayRetryAgent.trim() : UNSET_TICKET_AGENT}
                    onValueChange={(next) => {
                      if (retryFormLocked || next === UNSET_TICKET_AGENT) return
                      setRetryError(null)
                      const updated = changeAgent({ agent: retryAgent, cwd: retryCwd, model: retryModel }, next)
                      setRetryAgent(updated.agent)
                      setRetryModel(updated.model ?? '')
                    }}
                    disabled={retryFormLocked}
                  />
                </div>
                <div className="grid gap-3 md:grid-cols-2">
                  <Input
                    label="工作目录（绝对路径）"
                    placeholder="/Users/name/project 或 C:\\work\\project"
                    value={displayRetryCwd}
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
                    value={displayRetryModel}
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
                  value={displayRetryPrompt}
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
                    {retrying
                      ? ticketCopy.retryLocked
                      : submission.kind === 'uncertain'
                        ? submission.phase === 'ready_to_resubmit'
                          ? ticketCopy.unseenWillReuse
                          : ticketCopy.lockedNeedRefresh
                        : retryBlocker ?? ''}
                  </span>
                  <div className="flex justify-end gap-2">
                    {!guarded ? (
                      <Button type="button" variant="secondary" onClick={() => setRetryOpen(false)} disabled={busy || submissionBusy}>
                        取消
                      </Button>
                    ) : null}
                    <Button
                      type="submit"
                      disabled={
                        !ready ||
                        busy ||
                        submissionBusy ||
                        (submission.kind === 'uncertain' ? !canResubmit : Boolean(retryBlocker))
                      }
                    >
                      {retrying ? ticketCopy.dispatching : submission.kind === 'uncertain' ? ticketCopy.retryDispatch : ticketCopy.confirmRetry}
                    </Button>
                  </div>
                </div>
              </form>
            </Card>
          ) : null}

          {logs && detail ? (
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
    </div>
  )
}
