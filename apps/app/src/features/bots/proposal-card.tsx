import { Link } from '@tanstack/react-router'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  buildRetryTicketInput,
  isBotAgent,
  isTicketTerminal,
  proposalAwaitingSync,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  validateTargetNode,
  type BotAgent,
  type BotProposal,
  type TicketDraft,
} from '@vibeface/client/bots.ts'
import type { ProposalDecisionState } from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import {
  IDLE_TICKET_SUBMISSION,
  canExplicitReconcile,
  canManualResubmit,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  proposalRetryScope,
  ticketSubmissionStore,
  toTicketSubmissionConnection,
} from '@vibeface/client/ticket-submission.ts'
import {
  cancelTicket,
  getTicket,
  type RpcCaller,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Select } from '@vibeface/uiarc/select/select.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ArrowUpRight, Check, RefreshCw, RotateCcw, Square, X } from 'lucide-react'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'

const UNSET_NODE = '__unset__'
const UNSET_AGENT = '__invalid_agent__'

interface ProposalCardProps {
  proposal: BotProposal
  botDefaultNode?: string | null
  nodes: readonly NodeInfo[]
  nodesLoading?: boolean
  nodesError?: string | null
  decisionState: ProposalDecisionState
  rpc: RpcCaller | null
  onDispatch: (draft: TicketDraft) => Promise<void>
  onDismiss: () => Promise<void>
  onRefresh: () => void
  onReconcile?: () => void
  onRefreshNodes?: () => void
  onClearError: () => void
}

export function ProposalCard({
  proposal,
  botDefaultNode,
  nodes,
  nodesLoading = false,
  nodesError = null,
  decisionState,
  rpc,
  onDispatch,
  onDismiss,
  onRefresh,
  onReconcile,
  onRefreshNodes,
  onClearError,
}: ProposalCardProps) {
  const { ready, displayScope } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const activeNetworkId = networkId ?? displayScope?.network_id ?? null
  const linkedTicketId = proposal.state === 'linked' && proposal.ticket ? proposal.ticket.ticket_id : null

  // Local draft edits live independently of server refreshes so background updates never overwrite edits.
  // Do not silently fall back an empty/unauthorized agent to codex.
  const [draft, setDraft] = useState<TicketDraft>(() => ({
    title: proposal.draft.title,
    prompt: proposal.draft.prompt,
    cwd: proposal.draft.cwd,
    target_node: proposal.draft.target_node ?? botDefaultNode ?? null,
    agent: proposal.draft.agent,
    model: proposal.draft.model ?? null,
  }))
  const [validationError, setValidationError] = useState<string | null>(null)
  const [ticketActionBusy, setTicketActionBusy] = useState(false)
  const [preparingRetry, setPreparingRetry] = useState(false)
  const [ticketActionError, setTicketActionError] = useState<string | null>(null)

  // Manual retry state (strictly gated to known terminal tickets with explicit confirmation & reconciliation).
  const [retryConfirmOpen, setRetryConfirmOpen] = useState(false)
  const [retryError, setRetryError] = useState<string | null>(null)
  const [retriedTicket, setRetriedTicket] = useState<TicketSummary | null>(null)

  // Synchronous single-flight guards against rapid double-click / re-entrant submits.
  const decisionInFlightRef = useRef(false)
  const cancelSeqRef = useRef(0)
  const prepareSeqRef = useRef(0)
  const activeNetworkRef = useRef<string | null>(activeNetworkId)
  activeNetworkRef.current = activeNetworkId
  const activeTicketRef = useRef<string | null>(linkedTicketId)
  activeTicketRef.current = linkedTicketId

  const submissionScope = useMemo(
    () =>
      activeNetworkId && linkedTicketId
        ? proposalRetryScope(activeNetworkId, proposal.proposal_id, linkedTicketId)
        : null,
    [activeNetworkId, proposal.proposal_id, linkedTicketId],
  )
  const submissionConnection = useMemo(
    () => toTicketSubmissionConnection(ready, rpc),
    [ready, rpc],
  )
  const submission = useSyncExternalStore(
    ticketSubmissionStore.subscribe,
    () => ticketSubmissionStore.getEntry(submissionScope),
    () => IDLE_TICKET_SUBMISSION,
  )

  useEffect(() => {
    ticketSubmissionStore.syncConnection(submissionConnection)
  }, [submissionConnection])

  useEffect(() => {
    cancelSeqRef.current += 1
    prepareSeqRef.current += 1
    setTicketActionBusy(false)
    setPreparingRetry(false)
    setTicketActionError(null)
    setRetryError(null)
    setRetriedTicket(null)
    setRetryConfirmOpen(false)
  }, [activeNetworkId, proposal.proposal_id, linkedTicketId])

  const resolvedTarget = useMemo(
    () => resolveTargetNode(draft.target_node, nodes),
    [draft.target_node, nodes],
  )
  const targetCheck = useMemo(() => validateTargetNode(draft.target_node, nodes), [draft.target_node, nodes])

  const agentOptions = useMemo(() => {
    const base = BOT_AGENTS.map((id: BotAgent) => ({ value: id, label: BOT_AGENT_LABELS[id] }))
    if (!isBotAgent(draft.agent.trim())) {
      return [
        {
          value: UNSET_AGENT,
          label: draft.agent.trim() ? `无效代理（${draft.agent.trim()}），请重新选择` : '请选择执行代理',
        },
        ...base,
      ]
    }
    return base
  }, [draft.agent])

  const nodeOptions = useMemo(() => {
    const activeNodes = nodes.filter((n) => !n.revoked)
    const items = [
      { value: UNSET_NODE, label: '请选择目标节点' },
      ...activeNodes.map((n) => ({
        value: n.device_id,
        label: `${n.name || n.device_id.slice(0, 10)}（${n.online ? '在线' : '离线'}）`,
      })),
    ]
    if (draft.target_node && !activeNodes.some((n) => n.device_id === draft.target_node)) {
      const revokedMatch = nodes.find((n) => n.device_id === draft.target_node && n.revoked)
      items.push({
        value: draft.target_node,
        label: revokedMatch
          ? `${revokedMatch.name || draft.target_node.slice(0, 12)}（已移除，请改选）`
          : `${draft.target_node.slice(0, 12)}…（未在当前节点列表）`,
      })
    }
    return items
  }, [nodes, draft.target_node])

  if (proposal.state === 'dismissed') {
    return (
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2 text-sm text-secondary">
        <span className="min-w-0 break-words">{proposal.draft.title || '未命名任务提议'}</span>
        <Badge tone="neutral" size="sm">
          已忽略
        </Badge>
      </div>
    )
  }

  if (proposalAwaitingSync(proposal)) {
    return (
      <div className="flex flex-col gap-3 rounded-panel border border-border bg-surface p-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="min-w-0">
            <h4 className="text-sm font-medium text-foreground">{proposal.draft.title || '任务工单'}</h4>
            <p className="mt-0.5 text-xs text-secondary">
              {proposal.ticket_id
                ? `已关联工单 ${proposal.ticket_id.slice(0, 14)}…。继续派发会先检查目标设备，只在它未收到工单时补发。`
                : '正在派发并等待同步确认，请勿重复派发。'}
            </p>
          </div>
          <Badge tone="warning" size="sm">
            等待同步确认
          </Badge>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" variant="secondary" size="sm" onClick={onRefresh}>
            <RefreshCw className="h-3.5 w-3.5" />
            刷新状态
          </Button>
          {proposal.decision_ref ? (
            <Button type="button" variant="ghost" size="sm"
              disabled={!rpc || decisionState.busy}
              onClick={() => void onDispatch(proposal.draft)}>
              {decisionState.busy ? '正在检查…' : '检查并继续派发'}
            </Button>
          ) : null}
          {decisionState.error ? <Alert tone="danger" title={decisionState.error} /> : null}
        </div>
      </div>
    )
  }

  if (proposal.state === 'linked' && proposal.ticket) {
    const ticket = proposal.ticket
    const status = ticketStatusBadge(ticket)
    const ticketNode = resolveTargetNode(ticket.target_node, nodes)
    const ticketTargetCheck = validateTargetNode(ticket.target_node, nodes)
    const terminal = isTicketTerminal(ticket)

    const guarded = isTicketSubmissionGuarded(submission)
    const retrying = submission.kind === 'submitting'
    const reconciling = submission.kind === 'uncertain' && submission.phase === 'reconciling'
    const submissionBusy = isTicketSubmissionBusy(submission)
    const retryBusy = preparingRetry || submissionBusy
    const canReconcile = canExplicitReconcile(submission, submissionConnection)
    const canResubmit = canManualResubmit(submission, submissionConnection)
    const frozenRequest = submission.kind !== 'idle' ? submission.request : null
    const retryTargetNode = resolveTargetNode(
      frozenRequest ? frozenRequest.target_node : ticket.target_node,
      nodes,
    )
    const retryAgentLabel = frozenRequest ? frozenRequest.agent : ticket.agent
    const retryCwdLabel = frozenRequest ? frozenRequest.cwd : ticket.cwd

    async function handleCancelTicket() {
      if (!rpc || !ready || !ready.isCurrent() || ticketActionBusy || ticket.state !== 'open') return
      const startNetwork = ready.principal.network_id
      const startTicket = ticket.ticket_id
      const seq = ++cancelSeqRef.current
      setTicketActionBusy(true)
      setTicketActionError(null)
      try {
        await cancelTicket(rpc, ticket.ticket_id, 'cancelled from bot chat')
        if (
          seq !== cancelSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        onRefresh()
      } catch (error) {
        if (
          seq !== cancelSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        setTicketActionError(botErrorMessage(error, '取消工单'))
      } finally {
        if (seq === cancelSeqRef.current) setTicketActionBusy(false)
      }
    }

    async function handleReconcileRetry() {
      if (!ready || !submissionScope || !submissionConnection || !canReconcile || retryBusy || ticketActionBusy) return
      const startNetwork = ready.principal.network_id
      const startTicket = ticket.ticket_id
      setRetryError(null)
      const result = await ticketSubmissionStore.reconcile(submissionScope, submissionConnection)
      if (
        activeNetworkRef.current !== startNetwork ||
        activeTicketRef.current !== startTicket ||
        !ready.isCurrent()
      ) {
        return
      }
      if (result.outcome === 'found') {
        setRetryError(null)
        setRetryConfirmOpen(false)
        setRetriedTicket(result.ticket)
        onRefresh()
      } else if (result.outcome === 'not_found') {
        onRefresh()
      }
    }

    async function handleConfirmRetry() {
      if (!ready || !rpc || !submissionScope || !submissionConnection) {
        setRetryError('当前离线，连上设备后再派发。')
        return
      }
      if (retryBusy || ticketActionBusy) return

      const startNetwork = ready.principal.network_id
      const startTicket = ticket.ticket_id

      if (submission.kind === 'uncertain') {
        if (!canResubmit) {
          setRetryError('请先刷新状态，查看工单是否已创建。')
          return
        }
        setRetryError(null)
        const result = await ticketSubmissionStore.submit(
          submissionScope,
          submissionConnection,
          null,
          { actionLabel: '重新派发工单' },
        )
        if (
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        if (result.outcome === 'created') {
          setRetryError(null)
          setRetryConfirmOpen(false)
          setRetriedTicket(result.ticket)
          onRefresh()
        } else if (result.outcome === 'rejected' || result.outcome === 'blocked') {
          setRetryError(result.error)
        } else if (result.outcome === 'uncertain') {
          setRetryError(null)
        }
        return
      }

      if (!terminal) return
      const seq = ++prepareSeqRef.current
      setPreparingRetry(true)
      setRetryError(null)
      let initialInput = null
      try {
        const full = await getTicket(submissionConnection.rpc, ticket.ticket_id)
        if (
          seq !== prepareSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        if (!isTicketTerminal(full)) {
          setRetryError('该工单最新状态并非已结束，未创建新工单。')
          onRefresh()
          return
        }
        const validation = validateDispatchDraft(
          {
            title: full.title,
            prompt: full.prompt,
            cwd: full.cwd,
            target_node: full.target_node,
            agent: full.agent,
            model: full.model ?? null,
          },
          nodes,
        )
        if (validation) {
          setRetryError(`${validation} 可打开原工单详情修改后再派发。`)
          return
        }
        initialInput = buildRetryTicketInput(full, {})
      } catch (error) {
        if (
          seq !== prepareSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        setRetryError(botErrorMessage(error, '读取原工单详情'))
        return
      } finally {
        if (seq === prepareSeqRef.current) setPreparingRetry(false)
      }

      const result = await ticketSubmissionStore.submit(
        submissionScope,
        submissionConnection,
        initialInput,
        { actionLabel: '重新派发工单' },
      )
      if (
        activeNetworkRef.current !== startNetwork ||
        activeTicketRef.current !== startTicket ||
        !ready.isCurrent()
      ) {
        return
      }
      if (result.outcome === 'created') {
        setRetryError(null)
        setRetryConfirmOpen(false)
        setRetriedTicket(result.ticket)
        onRefresh()
      } else if (result.outcome === 'rejected' || result.outcome === 'blocked') {
        setRetryError(result.error)
      } else if (result.outcome === 'uncertain') {
        setRetryError(null)
      }
    }

    const retriedStatus = retriedTicket ? ticketStatusBadge(retriedTicket) : null

    return (
      <div className="flex flex-col gap-3 rounded-panel border border-border bg-surface p-4">
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="min-w-0 flex-1">
            <h4 className="break-words text-sm font-medium text-foreground">{ticket.title}</h4>
            <p className="mt-1 break-all text-xs text-secondary">
              节点：{ticketNode.kind === 'matched' ? ticketNode.label : ticket.target_node.slice(0, 12)} · 代理：
              {ticket.agent}
              {ticket.model ? ` (${ticket.model})` : ''} · 目录：{ticket.cwd}
            </p>
          </div>
          <Badge tone={status.tone} size="sm">
            {status.label}
          </Badge>
        </div>

        {ticket.failure_reason ? (
          <Alert tone="danger" title="失败说明">
            <span className="break-words">{ticket.failure_reason}</span>
          </Alert>
        ) : null}

        {ticket.cancel_reason ? (
          <p className="break-words text-xs text-secondary">取消说明：{ticket.cancel_reason}</p>
        ) : null}

        {ticketActionError ? (
          <Alert tone="danger" title={ticketActionError} onDismiss={() => setTicketActionError(null)} />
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

        <div className="flex flex-wrap items-center gap-2">
          <Link to="/tickets/$ticketId" params={{ ticketId: ticket.ticket_id }}>
            <Button type="button" variant="secondary" size="sm">
              查看结果与日志
              <ArrowUpRight className="h-3.5 w-3.5" />
            </Button>
          </Link>
          {ticket.state === 'open' ? (
            <Button
              type="button"
              variant="danger"
              size="sm"
              onClick={() => void handleCancelTicket()}
              disabled={ticketActionBusy || retryBusy || !rpc}
            >
              <Square className="h-3.5 w-3.5" />
              {ticketActionBusy ? '取消中…' : '取消工单'}
            </Button>
          ) : null}
          {terminal || guarded ? (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              onClick={() => {
                setRetryConfirmOpen((v) => (guarded ? true : !v))
                if (!guarded) setRetryError(null)
              }}
              disabled={ticketActionBusy || retryBusy || !rpc}
            >
              <RotateCcw className="h-3.5 w-3.5" />
              {guarded ? '查看重试进度' : '重新派发'}
            </Button>
          ) : null}
        </div>

        {(terminal && retryConfirmOpen) || guarded ? (
          <div className="flex flex-col gap-2 rounded-control border border-border bg-surface-muted p-3 text-sm">
            <p className="font-medium text-foreground">确认创建一张新工单？</p>
            <p className="text-xs text-secondary">
              将使用原工单的任务内容在「
              {retryTargetNode.kind === 'matched'
                ? retryTargetNode.label
                : (frozenRequest ? frozenRequest.target_node : ticket.target_node).slice(0, 12)}{' '}
              · {retryAgentLabel} · {retryCwdLabel}」重新派发，不会修改旧工单记录，也不会离开当前对话。
            </p>
            {!guarded && ticketTargetCheck.needsNodeRefresh && onRefreshNodes ? (
              <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
                <span>{ticketTargetCheck.error}</span>
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={onRefreshNodes}
                  disabled={nodesLoading}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                  刷新节点列表
                </Button>
              </div>
            ) : null}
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
                      disabled={!canReconcile || retryBusy || ticketActionBusy}
                    >
                      <RefreshCw className={`h-3.5 w-3.5 ${reconciling ? 'animate-spin' : ''}`} />
                      {reconciling ? '正在检查…' : '刷新状态'}
                    </Button>
                  </div>
                </div>
              </Alert>
            ) : null}
            {retryError ? (
              <Alert tone="danger" title={retryError} onDismiss={() => setRetryError(null)} />
            ) : null}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs text-secondary">
                {retrying || preparingRetry
                  ? '正在向目标节点派发新工单，内容和目标节点已锁定。'
                  : submission.kind === 'uncertain'
                    ? submission.phase === 'ready_to_resubmit'
                      ? '暂时没看到这张工单，重试时会沿用原来的内容、目标节点和编号。'
                      : '内容和目标节点已锁定，请先刷新状态。'
                    : ''}
              </span>
              <div className="flex flex-wrap justify-end gap-2">
                {!guarded ? (
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    onClick={() => {
                      setRetryConfirmOpen(false)
                      setRetryError(null)
                    }}
                    disabled={ticketActionBusy || retryBusy}
                  >
                    取消
                  </Button>
                ) : null}
                <Button
                  type="button"
                  size="sm"
                  onClick={() => void handleConfirmRetry()}
                  disabled={
                    !ready ||
                    !rpc ||
                    ticketActionBusy ||
                    retryBusy ||
                    (submission.kind === 'uncertain' && !canResubmit)
                  }
                >
                  {retrying || preparingRetry
                    ? '派发中…'
                    : submission.kind === 'uncertain'
                      ? '重试派发'
                      : '确认派发新工单'}
                </Button>
              </div>
            </div>
          </div>
        ) : null}
      </div>
    )
  }

  // Pending proposal: editable draft + resolved target summary + explicit confirm/dismiss.
  const dispatchBlocker = validateDispatchDraft(draft, nodes)
  const fieldsLocked = decisionState.busy || decisionState.uncertain || decisionState.reconciling
  const uncertainDecision = decisionState.uncertain ? decisionState.decision : null
  const canSubmitDispatch =
    !decisionState.busy &&
    !decisionState.reconciling &&
    (!decisionState.uncertain
      ? !dispatchBlocker
      : uncertainDecision === 'dispatch' && decisionState.reconciled)
  const canSubmitDismiss =
    !decisionState.busy &&
    !decisionState.reconciling &&
    (!decisionState.uncertain
      ? true
      : uncertainDecision === 'dismiss' && decisionState.reconciled)

  async function handleDispatch() {
    if (decisionInFlightRef.current || !canSubmitDispatch) return
    if (!decisionState.uncertain) {
      const err = validateDispatchDraft(draft, nodes)
      if (err) {
        setValidationError(err)
        return
      }
    }
    setValidationError(null)
    decisionInFlightRef.current = true
    try {
      await onDispatch(draft)
    } finally {
      decisionInFlightRef.current = false
    }
  }

  async function handleDismiss() {
    if (decisionInFlightRef.current || !canSubmitDismiss) return
    setValidationError(null)
    decisionInFlightRef.current = true
    try {
      await onDismiss()
    } finally {
      decisionInFlightRef.current = false
    }
  }

  return (
    <div className="flex flex-col gap-3 rounded-panel border border-border bg-surface p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h4 className="text-sm font-medium text-foreground">待确认工单草稿</h4>
        <Badge tone={decisionState.uncertain ? 'warning' : 'info'} size="sm">
          {decisionState.uncertain ? '确认中' : '待确认'}
        </Badge>
      </div>

      {nodesError ? (
        <Alert tone="warning" title="节点列表刷新失败">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span>{nodesError}</span>
            {onRefreshNodes ? (
              <Button
                type="button"
                variant="secondary"
                size="sm"
                onClick={onRefreshNodes}
                disabled={nodesLoading}
              >
                <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                刷新节点列表
              </Button>
            ) : null}
          </div>
        </Alert>
      ) : null}

      <div className="grid gap-3">
        <Input
          label="标题"
          value={draft.title}
          onChange={(e) => {
            if (fieldsLocked) return
            setValidationError(null)
            setDraft((prev) => ({ ...prev, title: e.target.value }))
          }}
          disabled={fieldsLocked}
        />

        <div className="grid gap-3 md:grid-cols-2">
          <div className="flex flex-col gap-1.5">
            <Select
              label="目标节点"
              options={nodeOptions}
              value={draft.target_node || UNSET_NODE}
              onValueChange={(next) => {
                if (fieldsLocked) return
                setValidationError(null)
                setDraft((prev) => ({ ...prev, target_node: next === UNSET_NODE ? null : next }))
              }}
              disabled={fieldsLocked}
            />
            {targetCheck.needsNodeRefresh && onRefreshNodes ? (
              <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-warning">
                <span>{targetCheck.error}</span>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={onRefreshNodes}
                  disabled={nodesLoading || fieldsLocked}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${nodesLoading ? 'animate-spin' : ''}`} />
                  刷新节点
                </Button>
              </div>
            ) : null}
          </div>
          <Select
            label="执行代理"
            options={agentOptions}
            value={isBotAgent(draft.agent.trim()) ? draft.agent.trim() : UNSET_AGENT}
            onValueChange={(next) => {
              if (fieldsLocked || next === UNSET_AGENT) return
              setValidationError(null)
              setDraft((prev) => ({ ...prev, agent: next }))
            }}
            disabled={fieldsLocked}
          />
        </div>

        <div className="grid gap-3 md:grid-cols-2">
          <Input
            label="工作目录（绝对路径）"
            placeholder="/Users/name/project 或 C:\\work\\project"
            value={draft.cwd}
            onChange={(e) => {
              if (fieldsLocked) return
              setValidationError(null)
              setDraft((prev) => ({ ...prev, cwd: e.target.value }))
            }}
            disabled={fieldsLocked}
          />
          <Input
            label="模型（可选）"
            placeholder="留空使用节点默认"
            value={draft.model ?? ''}
            onChange={(e) => {
              if (fieldsLocked) return
              setDraft((prev) => ({ ...prev, model: e.target.value.trim() || null }))
            }}
            disabled={fieldsLocked}
          />
        </div>

        <Textarea
          label="任务说明"
          value={draft.prompt}
          onChange={(e) => {
            if (fieldsLocked) return
            setValidationError(null)
            setDraft((prev) => ({ ...prev, prompt: e.target.value }))
          }}
          rows={3}
          disabled={fieldsLocked}
        />
      </div>

      <div className="rounded-control border border-border bg-surface-muted px-3 py-2 text-xs text-secondary">
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span>
            目标节点：
            <span className="font-medium text-foreground">
              {resolvedTarget.kind === 'matched'
                ? `${resolvedTarget.label}（${resolvedTarget.node.revoked ? '已移除' : resolvedTarget.node.online ? '在线' : '离线'}）`
                : resolvedTarget.kind === 'unknown'
                  ? `${resolvedTarget.label}（不在当前节点列表）`
                  : '未选择'}
            </span>
          </span>
          <span>
            代理：<span className="font-medium text-foreground">{draft.agent || '未选择'}</span>
          </span>
          <span>
            模型：<span className="font-medium text-foreground">{draft.model || '节点默认'}</span>
          </span>
          <span className="break-all">
            目录：<span className="font-mono text-foreground">{draft.cwd || '未填写'}</span>
          </span>
        </div>
        {resolvedTarget.kind === 'matched' && !resolvedTarget.node.revoked && !resolvedTarget.node.online ? (
          <p className="mt-1 text-warning">所选节点当前离线，派发后需等节点上线或可能被拒绝。</p>
        ) : null}
      </div>

      {validationError ? (
        <Alert tone="danger" title={validationError} onDismiss={() => setValidationError(null)} />
      ) : null}

      {decisionState.error ? (
        <Alert
          tone="danger"
          title={decisionState.uncertain ? '提交结果尚未确认' : '提交未完成'}
          onDismiss={decisionState.uncertain ? undefined : onClearError}
        >
          <div className="flex flex-col gap-2">
            <span>{decisionState.error}</span>
            {decisionState.uncertain ? (
              <div className="flex flex-wrap gap-2">
                <Button
                  type="button"
                  variant="secondary"
                  size="sm"
                  onClick={onReconcile ?? onRefresh}
                  disabled={decisionState.reconciling || decisionState.busy}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${decisionState.reconciling ? 'animate-spin' : ''}`} />
                  {decisionState.reconciling ? '正在检查…' : '刷新状态'}
                </Button>
              </div>
            ) : null}
          </div>
        </Alert>
      ) : null}

      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xs text-secondary">
          {decisionState.uncertain
            ? decisionState.reconciled
              ? '这份草稿还在等待确认，重试会沿用原来的内容。'
              : '内容已保留，请先刷新状态。'
            : dispatchBlocker
              ? dispatchBlocker
              : '确认无误后将直接向目标节点派发工单。'}
        </span>
        <div className="flex flex-wrap gap-2">
          <Button
            type="button"
            variant="secondary"
            size="sm"
            onClick={() => void handleDismiss()}
            disabled={!canSubmitDismiss}
          >
            <X className="h-3.5 w-3.5" />
            {decisionState.uncertain && uncertainDecision === 'dismiss' ? '再次忽略' : '忽略'}
          </Button>
          <Button
            type="button"
            size="sm"
            onClick={() => void handleDispatch()}
            disabled={!canSubmitDispatch}
          >
            <Check className="h-3.5 w-3.5" />
            {decisionState.busy
              ? '提交中…'
              : decisionState.uncertain && uncertainDecision === 'dispatch'
                ? '重试派发'
                : '确认并派发'}
          </Button>
        </div>
      </div>
    </div>
  )
}
