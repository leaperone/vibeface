import { changeAgent, changeTarget } from '@vibeface/client/execution-target.ts'
import { ProjectPicker } from '@/features/bots/project-picker'
import { Button } from '@/components/arc/button'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, ApprovalPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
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
import { proposalDraftForReview, type ProposalDecisionState } from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import {
  IDLE_TICKET_SUBMISSION,
  canExplicitReconcile,
  canManualResubmit,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  prepareTicketRetry,
  ticketCopy,
  ticketRetryScope,
  ticketSubmissionStore,
  toTicketSubmissionConnection,
} from '@vibeface/client/ticket-submission.ts'
import {
  cancelTicket,
  type RpcCaller,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { useDispatchSettling, useLiveProposalRpc } from '@vibeface/client/proposal-card-state.ts'
import { router, usePreventRemove } from 'expo-router'
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { Alert, View } from 'react-native'
import { draftEditLabel } from './bot-settings-state'
import { NodePicker } from './node-picker'

interface MobileProposalCardProps {
  proposal: BotProposal
  prerequisite?: string | null
  stepPrefix?: string
  edits?: Map<string, TicketDraft>
  editKey: string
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
}

const toneClass: Record<ReturnType<typeof ticketStatusBadge>['tone'], string> = {
  info: 'text-info',
  success: 'text-success',
  danger: 'text-danger',
  warning: 'text-warning',
  neutral: 'text-secondary',
}

export function MobileProposalCard({
  proposal,
  prerequisite,
  stepPrefix = '',
  edits,
  editKey,
  botDefaultNode,
  nodes,
  nodesLoading = false,
  nodesError = null,
  decisionState,
  rpc: connection,
  onDispatch,
  onDismiss,
  onRefresh,
  onReconcile,
  onRefreshNodes,
}: MobileProposalCardProps) {
  const { ready, displayScope } = useDevice()
  const rpc = useLiveProposalRpc(proposal, connection)
  const networkId = ready?.principal.network_id ?? null
  const activeNetworkId = networkId ?? displayScope?.network_id ?? null
  const linkedTicketId = proposal.state === 'linked' && proposal.ticket ? proposal.ticket.ticket_id : null

  // Local edits live per proposal_id so background refreshes never overwrite edits.
  // Do not silently fall back an empty/unauthorized agent to codex.
  const initialDraft = useRef<TicketDraft>({
    ...proposal.draft,
    target_node: proposal.draft.target_node ?? botDefaultNode ?? null,
    model: proposal.draft.model ?? null,
  })
  const [localDraft, setDraft] = useState<TicketDraft>(() => edits?.get(editKey) ?? initialDraft.current)
  const [editingDraft, setEditingDraft] = useState(() => Boolean(edits?.has(editKey)))
  const hasEdits = (Object.keys(initialDraft.current) as (keyof TicketDraft)[]).some(
    field => initialDraft.current[field] !== localDraft[field],
  )
  useEffect(() => {
    if (proposal.state === 'pending' && hasEdits) edits?.set(editKey, localDraft)
    else edits?.delete(editKey)
  }, [edits, editKey, proposal.state, hasEdits, localDraft])
  usePreventRemove(proposal.state === 'pending' && hasEdits && !decisionState.busy && !decisionState.uncertain, ({ repeat }) => {
    Alert.alert('放弃工单修改？', '离开对话会丢失这张工单尚未提交的修改。', [
      { text: '继续编辑', style: 'cancel' },
      { text: '放弃修改', style: 'destructive', onPress: () => { edits?.delete(editKey); setDraft(initialDraft.current); repeat() } },
    ])
  })
  const draft = proposalDraftForReview(localDraft, decisionState)
  const [validationError, setValidationError] = useState<string | null>(null)
  const [ticketBusy, setTicketBusy] = useState(false)
  const [ticketError, setTicketError] = useState<string | null>(null)
  const [retryOpen, setRetryOpen] = useState(false)
  const [retryError, setRetryError] = useState<string | null>(null)
  const [retriedTicket, setRetriedTicket] = useState<TicketSummary | null>(null)

  const decisionInFlightRef = useRef(false)
  const cancelSeqRef = useRef(0)
  const activeNetworkRef = useRef<string | null>(activeNetworkId)
  activeNetworkRef.current = activeNetworkId
  const activeTicketRef = useRef<string | null>(linkedTicketId)
  activeTicketRef.current = linkedTicketId

  const submissionScope = useMemo(
    () =>
      activeNetworkId && linkedTicketId
        ? ticketRetryScope(activeNetworkId, linkedTicketId)
        : null,
    [activeNetworkId, linkedTicketId],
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
    setTicketBusy(false)
    setTicketError(null)
    setRetryError(null)
    setRetriedTicket(null)
    setRetryOpen(false)
  }, [activeNetworkId, proposal.proposal_id, linkedTicketId])

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )
  const resolvedTarget = useMemo(() => resolveTargetNode(draft.target_node, nodes), [draft.target_node, nodes])
  const settling = useDispatchSettling(proposal, decisionState)

  if (proposal.state === 'dismissed') {
    return (
      <View className="flex-row items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2">
        <Text className="min-w-0 flex-1 text-sm text-secondary">{stepPrefix}{proposal.draft.title || '未命名任务提议'}</Text>
        <Text className="text-xs text-muted">已忽略</Text>
      </View>
    )
  }

  if (settling && rpc) {
    return (
      <AlertPanel role="status">
        <View className="flex-row items-center justify-between gap-2">
          <Text className="min-w-0 flex-1 text-sm font-medium text-foreground">
            {stepPrefix}{proposal.draft.title || '任务工单'}
          </Text>
          <Text className="text-xs font-medium text-info">{ticketCopy.dispatching}</Text>
        </View>
        <Text className="text-xs text-secondary">{ticketCopy.syncingDispatch}</Text>
      </AlertPanel>
    )
  }

  if (proposalAwaitingSync(proposal)) {
    return (
      <AlertPanel>
        <View className="flex-row items-center justify-between gap-2">
          <Text className="min-w-0 flex-1 text-sm font-medium text-foreground">
            {stepPrefix}{proposal.draft.title || '任务工单'}
          </Text>
          <Text className="text-xs font-medium text-warning">等待同步确认</Text>
        </View>
        <Text className="text-xs text-secondary">
          {proposal.ticket_id
            ? `已关联工单 ${proposal.ticket_id.slice(0, 14)}…。继续派发会先检查目标设备，只在它未收到工单时补发。`
            : '正在派发并等待同步确认，请勿重复派发。'}
        </Text>
        <View className="flex-row flex-wrap gap-2">
          <Button variant="secondary" size="sm" onPress={onRefresh} disabled={!rpc}>
            <Text>{ticketCopy.refreshStatus}</Text>
          </Button>
          {proposal.decision_ref ? (
            <Button variant="ghost" size="sm" disabled={!rpc || decisionState.busy}
              onPress={() => void onDispatch(proposal.draft)}>
              <Text>{decisionState.busy ? ticketCopy.checking : '检查并继续派发'}</Text>
            </Button>
          ) : null}
          {decisionState.error ? <Text className="text-xs text-danger">{decisionState.error}</Text> : null}
        </View>
      </AlertPanel>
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
    const preparingRetry = submission.kind === 'preparing'
    const retryBusy = submissionBusy
    const canReconcile = canExplicitReconcile(submission, submissionConnection)
    const canResubmit = canManualResubmit(submission, submissionConnection)
    const frozenRequest = submission.kind !== 'idle' ? submission.request : null
    const retryTargetNode = resolveTargetNode(
      frozenRequest ? frozenRequest.target_node : ticket.target_node,
      nodes,
    )
    const retryAgentLabel = frozenRequest ? frozenRequest.agent : ticket.agent
    const retryCwdLabel = frozenRequest ? frozenRequest.cwd : ticket.cwd

    async function handleCancel() {
      if (!rpc || !ready || !ready.isCurrent() || ticketBusy || ticket.state !== 'open') return
      const startNetwork = ready.principal.network_id
      const startTicket = ticket.ticket_id
      const seq = ++cancelSeqRef.current
      setTicketBusy(true)
      setTicketError(null)
      try {
        await cancelTicket(rpc, ticket.ticket_id, 'cancelled from mobile bot chat')
        if (
          seq !== cancelSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        onRefresh()
      } catch (err) {
        if (
          seq !== cancelSeqRef.current ||
          activeNetworkRef.current !== startNetwork ||
          activeTicketRef.current !== startTicket ||
          !ready.isCurrent()
        ) {
          return
        }
        setTicketError(botErrorMessage(err, '取消工单'))
      } finally {
        if (seq === cancelSeqRef.current) setTicketBusy(false)
      }
    }

    async function handleReconcileRetry() {
      if (!ready || !submissionScope || !submissionConnection || !canReconcile || retryBusy || ticketBusy) return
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
        setRetryOpen(false)
        setRetriedTicket(result.ticket)
        onRefresh()
      } else if (result.outcome === 'not_found') {
        onRefresh()
      }
    }

    async function handleRetry() {
      if (!ready || !rpc || !submissionScope || !submissionConnection) {
        setRetryError(ticketCopy.offlineSubmit)
        return
      }
      if (retryBusy || ticketBusy) return

      const startNetwork = ready.principal.network_id
      const startTicket = ticket.ticket_id

      if (submission.kind === 'uncertain' && !canResubmit) {
        setRetryError(ticketCopy.needReconcile)
        return
      }
      if (!terminal && !canResubmit) return
      setRetryError(null)
      const result = await ticketSubmissionStore.submit(
        submissionScope,
        submissionConnection,
        canResubmit ? null : () => prepareTicketRetry(submissionConnection.rpc, startTicket, nodes),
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
        setRetryOpen(false)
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
      <Card>
        <View className="flex-row items-start justify-between gap-2">
          <View className="min-w-0 flex-1">
            <Text className="text-sm font-medium text-foreground">{stepPrefix}{ticket.title}</Text>
            <Text className="mt-1 text-xs text-secondary">
              节点：{ticketNode.kind === 'matched' ? ticketNode.label : ticket.target_node.slice(0, 12)} · 代理：
              {ticket.agent}
              {ticket.model ? ` (${ticket.model})` : ''} · {ticket.cwd}
            </Text>
          </View>
          <Text className={`text-xs font-medium ${toneClass[status.tone]}`}>{status.label}</Text>
        </View>

        {ticket.failure_reason ? (
          <AlertPanel>
            <Text className="text-xs text-danger">失败说明：{ticket.failure_reason}</Text>
          </AlertPanel>
        ) : null}

        {ticket.cancel_reason ? (
          <Text className="text-xs text-secondary">取消说明：{ticket.cancel_reason}</Text>
        ) : null}

        {ticketError ? (
          <AlertPanel>
            <Text className="text-xs text-danger">{ticketError}</Text>
          </AlertPanel>
        ) : null}

        {retriedTicket && retriedStatus ? (
          <AlertPanel>
            <View className="flex-row items-center justify-between gap-2">
              <Text className="min-w-0 flex-1 text-xs font-medium text-success">
                已派发新工单：{retriedTicket.title}
              </Text>
              <Text className={`text-xs font-medium ${toneClass[retriedStatus.tone]}`}>
                {retriedStatus.label}
              </Text>
            </View>
            <Text className="text-xs text-secondary">
              {retriedTicket.ticket_id.slice(0, 16)}… · {retriedTicket.agent} · {retriedTicket.cwd}
            </Text>
            <Button
              variant="secondary"
              size="sm"
              onPress={() => router.push(`/ticket/${retriedTicket.ticket_id}` as never)}
            >
              <Text>打开新工单</Text>
            </Button>
          </AlertPanel>
        ) : null}

        <View className="flex-row flex-wrap gap-2">
          <Button
            variant="secondary"
            size="sm"
            disabled={!rpc}
            onPress={() => router.push(`/ticket/${ticket.ticket_id}` as never)}
          >
            <Text>查看结果与日志</Text>
          </Button>
          {ticket.state === 'open' ? (
            <Button
              variant="danger"
              size="sm"
              onPress={() => void handleCancel()}
              disabled={ticketBusy || retryBusy || !rpc}
            >
              <Text>{ticketBusy ? '取消中…' : '取消工单'}</Text>
            </Button>
          ) : null}
          {terminal || guarded ? (
            <Button
              variant="ghost"
              size="sm"
              onPress={() => {
                setRetryOpen((v) => (guarded ? true : !v))
                if (!guarded) setRetryError(null)
              }}
              disabled={ticketBusy || retryBusy || !rpc}
            >
              <Text>{guarded ? ticketCopy.viewRetryProgress : ticketCopy.retryAgain}</Text>
            </Button>
          ) : null}
        </View>

        {(terminal && retryOpen) || guarded ? (
          <View className="gap-2 rounded-control border border-border bg-surface-muted p-3">
            <Text className="text-sm font-medium text-foreground">{frozenRequest ? frozenRequest.title : '确认创建一张新工单？'}</Text>
            {frozenRequest ? <Text className="text-xs text-secondary">{frozenRequest.prompt}</Text> : null}
            <Text className="text-xs text-secondary">
              {frozenRequest ? '已提交的执行设置为「' : '将使用原工单内容重新派发至「'}
              {retryTargetNode.kind === 'matched'
                ? retryTargetNode.label
                : (frozenRequest ? frozenRequest.target_node : ticket.target_node).slice(0, 12)}{' '}
              · {retryAgentLabel} · {retryCwdLabel} · {frozenRequest ? frozenRequest.model || '默认模型' : ticket.model || '默认模型'}」。
              {frozenRequest ? '' : '原工单保持不变。'}
            </Text>
            {!guarded && ticketTargetCheck.needsNodeRefresh && onRefreshNodes ? (
              <View className="gap-1.5">
                <Text className="text-xs text-warning">{ticketTargetCheck.error}</Text>
                <Button variant="secondary" size="sm" onPress={onRefreshNodes} disabled={nodesLoading}>
                  <Text>{nodesLoading ? '刷新中…' : '刷新节点列表'}</Text>
                </Button>
              </View>
            ) : null}
            {submission.kind === 'uncertain' ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{submission.message}</Text>
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => void handleReconcileRetry()}
                  disabled={!canReconcile || retryBusy || ticketBusy}
                >
                  <Text>{reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}</Text>
                </Button>
              </AlertPanel>
            ) : null}
            {retryError ? <Text className="text-xs text-danger">{retryError}</Text> : null}
            {retrying || preparingRetry || submission.kind === 'uncertain' ? (
              <Text className="text-xs text-secondary">
                {retrying || preparingRetry
                  ? ticketCopy.retryLocked
                  : submission.kind === 'uncertain' && submission.phase === 'ready_to_resubmit'
                    ? ticketCopy.unseenWillReuse
                    : ticketCopy.lockedNeedRefresh}
              </Text>
            ) : null}
            <View className="flex-row flex-wrap justify-end gap-2">
              {!guarded ? (
                <Button variant="secondary" size="sm" onPress={() => setRetryOpen(false)} disabled={ticketBusy || retryBusy}>
                  <Text>取消</Text>
                </Button>
              ) : null}
              <Button
                size="sm"
                onPress={() => void handleRetry()}
                disabled={
                  !ready ||
                  !rpc ||
                  ticketBusy ||
                  retryBusy ||
                  (submission.kind === 'uncertain' && !canResubmit)
                }
              >
                <Text>
                  {retrying || preparingRetry
                    ? ticketCopy.dispatching
                    : submission.kind === 'uncertain'
                      ? ticketCopy.retryDispatch
                      : ticketCopy.confirmRetry}
                </Text>
              </Button>
            </View>
          </View>
        ) : null}
      </Card>
    )
  }

  if (!rpc) {
    return (
      <ApprovalPanel>
        <View className="flex-row items-center justify-between gap-2">
          <Text className="text-sm font-medium text-foreground">{stepPrefix}工单草稿</Text>
          <Text className="text-xs font-medium text-info">待确认</Text>
        </View>
        <View className="gap-1">
          <Text className="font-medium">{draft.title || '未填写标题'}</Text>
          <Text selectable className="text-sm">{draft.prompt || '未填写任务说明'}</Text>
        </View>
        <View className="gap-1 rounded-control border border-border bg-surface-muted p-3">
          <Text className="text-xs text-secondary">
            代理：{draft.agent || '未选择'} · 模型：{draft.model || '节点默认'}
          </Text>
          <Text className="font-mono text-xs text-secondary">目录：{draft.cwd || '未填写'}</Text>
        </View>
        <Text className="text-xs text-secondary">重新连接后可以处理这张草稿。</Text>
      </ApprovalPanel>
    )
  }

  // Pending proposal: editable fields + resolved target summary + explicit confirm/dismiss.
  const draftProblem = validateDispatchDraft(draft, nodes)
  const blocker = prerequisite ?? draftProblem
  const fieldsLocked = decisionState.busy || decisionState.uncertain || decisionState.reconciling
  const uncertainDecision = decisionState.uncertain ? decisionState.decision : null
  const canSubmitDispatch =
    !decisionState.busy &&
    !decisionState.reconciling &&
    (!decisionState.uncertain ? !blocker : uncertainDecision === 'dispatch' && decisionState.reconciled)
  const canSubmitDismiss =
    !decisionState.busy &&
    !decisionState.reconciling &&
    (!decisionState.uncertain ? true : uncertainDecision === 'dismiss' && decisionState.reconciled)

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
    <ApprovalPanel>
      <View className="flex-row items-center justify-between gap-2">
        <Text className="text-sm font-medium text-foreground">{stepPrefix}工单草稿</Text>
        <Text className={`text-xs font-medium ${decisionState.uncertain ? 'text-warning' : 'text-info'}`}>
          {decisionState.uncertain ? '确认中' : '待确认'}
        </Text>
      </View>

      {editingDraft && !fieldsLocked ? (
        <>
          <View className="gap-2">
            <Text className="text-xs text-secondary">标题</Text>
            <Input accessibilityLabel="工单标题"
              value={draft.title}
              onChangeText={(title) => {
                if (fieldsLocked) return
                setValidationError(null)
                setDraft((prev) => ({ ...prev, title }))
              }}
              editable={!fieldsLocked}
            />
          </View>

          <NodePicker
            label="目标节点"
            nodes={nodes}
            value={draft.target_node ?? null}
            onChange={(target_node) => {
              if (fieldsLocked) return
              setValidationError(null)
              setDraft(prev => changeTarget(prev, target_node, nodes))
            }}
            disabled={fieldsLocked}
            refreshing={nodesLoading}
            nodesError={nodesError}
            onRefreshNodes={onRefreshNodes}
          />

          <View className="gap-2">
            <Text className="text-xs text-secondary">执行代理</Text>
            <Segmented
              options={agentOptions}
              value={draft.agent}
              onChange={(agent) => {
                if (fieldsLocked) return
                setValidationError(null)
                setDraft(prev => changeAgent(prev, agent))
              }}
              disabled={fieldsLocked}
            />
            {!isBotAgent(draft.agent.trim()) ? (
              <Text className="text-xs text-danger">
                当前代理「{draft.agent || '未设置'}」不受支持，请改选 Codex、Claude Code 或 Antigravity。
              </Text>
            ) : null}
          </View>

          <View className="gap-2">
            <Text className="text-xs text-secondary">工作目录（绝对路径）</Text>
            <Input accessibilityLabel="工作目录"
              placeholder="/Users/name/project 或 C:\\work\\project"
              value={draft.cwd}
              onChangeText={(cwd) => {
                if (fieldsLocked) return
                setValidationError(null)
                setDraft((prev) => ({ ...prev, cwd }))
              }}
              editable={!fieldsLocked}
            />
          </View>

          <ProjectPicker key={draft.target_node} nodes={nodes} target={draft.target_node} cwd={draft.cwd}
            disabled={fieldsLocked} onSelect={cwd => { setValidationError(null); setDraft(prev => ({ ...prev, cwd })) }} />

          <View className="gap-2">
            <Text className="text-xs text-secondary">模型（可选，留空用节点默认）</Text>
            <Input
              placeholder="留空用节点默认"
              value={draft.model ?? ''}
              onChangeText={(text) => {
                if (fieldsLocked) return
                setDraft((prev) => ({ ...prev, model: text.trim() || null }))
              }}
              editable={!fieldsLocked}
            />
          </View>

          <View className="gap-2">
            <Text className="text-xs text-secondary">任务说明</Text>
            <Textarea accessibilityLabel="任务说明"
              value={draft.prompt}
              onChangeText={(prompt) => {
                if (fieldsLocked) return
                setValidationError(null)
                setDraft((prev) => ({ ...prev, prompt }))
              }}
              editable={!fieldsLocked}
            />
          </View>
        </>
      ) : (
        <View className="gap-1">
          <Text className="font-medium">{draft.title || '未填写标题'}</Text>
          <Text selectable className="text-sm">{draft.prompt || '未填写任务说明'}</Text>
        </View>
      )}

      <View className="gap-1 rounded-control border border-border bg-surface-muted p-3">
        <Text className="text-xs text-secondary">
          目标节点：
          {resolvedTarget.kind === 'matched'
            ? `${resolvedTarget.label}（${resolvedTarget.node.revoked ? '已移除' : resolvedTarget.node.online ? '在线' : '离线'}）`
            : resolvedTarget.kind === 'unknown'
              ? `${resolvedTarget.label}（未在当前节点列表）`
              : '未选择'}
        </Text>
        <Text className="text-xs text-secondary">
          代理：{draft.agent || '未选择'} · 模型：{draft.model || '节点默认'}
        </Text>
        <Text className="font-mono text-xs text-secondary">目录：{draft.cwd || '未填写'}</Text>
        {resolvedTarget.kind === 'matched' && !resolvedTarget.node.revoked && !resolvedTarget.node.online ? (
          <Text className="text-xs text-warning">所选节点当前离线，派发后需等节点上线或可能被拒绝。</Text>
        ) : null}
      </View>

      {!fieldsLocked ? (
        <Button variant="secondary" accessibilityState={{ expanded: editingDraft }} onPress={() => setEditingDraft(value => !value)}>
          <Text>{draftEditLabel(editingDraft, draftProblem)}</Text>
        </Button>
      ) : null}

      {validationError ? (
        <AlertPanel>
          <Text className="text-xs text-danger">{validationError}</Text>
        </AlertPanel>
      ) : null}

      {decisionState.error ? (
        <AlertPanel>
          <Text className="text-xs text-danger">{decisionState.error}</Text>
          {decisionState.uncertain ? (
            <Button
              variant="secondary"
              size="sm"
              onPress={onReconcile ?? onRefresh}
              disabled={decisionState.reconciling || decisionState.busy}
            >
              <Text>{decisionState.reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}</Text>
            </Button>
          ) : null}
        </AlertPanel>
      ) : null}

      <Text className="text-xs text-secondary">
        {decisionState.uncertain
          ? decisionState.reconciled
            ? '这份草稿还在等待确认，重试会沿用原来的内容。'
            : '内容已保留，请先刷新状态。'
          : blocker ?? ''}
      </Text>

      <View className="flex-row flex-wrap justify-end gap-2">
        <Button variant="secondary" size="sm" onPress={() => void handleDismiss()} disabled={!canSubmitDismiss}>
          <Text>{decisionState.uncertain && uncertainDecision === 'dismiss' ? '再次忽略' : '忽略'}</Text>
        </Button>
        <Button size="sm" onPress={() => void handleDispatch()} disabled={!canSubmitDispatch}>
          <Text>
            {decisionState.busy
              ? '提交中…'
              : decisionState.uncertain && uncertainDecision === 'dispatch'
                ? ticketCopy.retryDispatch
                : '确认并派发'}
          </Text>
        </Button>
      </View>
    </ApprovalPanel>
  )
}
