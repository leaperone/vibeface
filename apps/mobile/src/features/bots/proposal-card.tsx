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
  buildRetryTicketInput,
  createCallRef,
  isBotAgent,
  isTicketTerminal,
  isUncertainWriteError,
  proposalAwaitingSync,
  reconcileTicketWrite,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  validateTargetNode,
  type BotAgent,
  type BotProposal,
  type PendingTicketWrite,
  type TicketDraft,
} from '@vibeface/client/bots.ts'
import type { ProposalDecisionState } from '@vibeface/client/bots-store.ts'
import type { NodeInfo } from '@vibeface/client/nodes.ts'
import {
  cancelTicket,
  createTicket,
  getTicket,
  type RpcCaller,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { router } from 'expo-router'
import { useMemo, useRef, useState } from 'react'
import { View } from 'react-native'
import { NodePicker } from './node-picker'

interface MobileProposalCardProps {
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
}: MobileProposalCardProps) {
  // Local edits live per proposal_id so background refreshes never overwrite edits.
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
  const [ticketBusy, setTicketBusy] = useState(false)
  const [ticketError, setTicketError] = useState<string | null>(null)
  const [retryOpen, setRetryOpen] = useState(false)
  const [pendingRetry, setPendingRetry] = useState<PendingTicketWrite | null>(null)
  const [retryError, setRetryError] = useState<string | null>(null)
  const [retriedTicket, setRetriedTicket] = useState<TicketSummary | null>(null)

  const decisionInFlightRef = useRef(false)
  const cancelInFlightRef = useRef(false)
  const retryInFlightRef = useRef(false)
  const retryReconcileInFlightRef = useRef(false)

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )
  const resolvedTarget = useMemo(() => resolveTargetNode(draft.target_node, nodes), [draft.target_node, nodes])

  if (proposal.state === 'dismissed') {
    return (
      <View className="flex-row items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2">
        <Text className="min-w-0 flex-1 text-sm text-secondary">{proposal.draft.title || '未命名任务提议'}</Text>
        <Text className="text-xs text-muted">已忽略</Text>
      </View>
    )
  }

  if (proposalAwaitingSync(proposal)) {
    return (
      <AlertPanel>
        <View className="flex-row items-center justify-between gap-2">
          <Text className="min-w-0 flex-1 text-sm font-medium text-foreground">
            {proposal.draft.title || '任务工单'}
          </Text>
          <Text className="text-xs font-medium text-warning">等待同步确认</Text>
        </View>
        <Text className="text-xs text-secondary">
          {proposal.ticket_id
            ? `已关联工单 ${proposal.ticket_id.slice(0, 14)}…。继续派发会先检查目标设备，只在它未收到工单时补发。`
            : '正在派发并等待同步确认，请勿重复派发。'}
        </Text>
        <View className="flex-row flex-wrap gap-2">
          <Button variant="secondary" size="sm" onPress={onRefresh}>
            <Text>刷新状态</Text>
          </Button>
          {proposal.decision_ref ? (
            <Button variant="ghost" size="sm" disabled={!rpc || decisionState.busy}
              onPress={() => void onDispatch(proposal.draft)}>
              <Text>{decisionState.busy ? '正在检查…' : '检查并继续派发'}</Text>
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

    async function handleCancel() {
      if (!rpc || cancelInFlightRef.current || ticketBusy || ticket.state !== 'open') return
      cancelInFlightRef.current = true
      setTicketBusy(true)
      setTicketError(null)
      try {
        await cancelTicket(rpc, ticket.ticket_id, 'cancelled from mobile bot chat')
        onRefresh()
      } catch (err) {
        setTicketError(botErrorMessage(err, '取消工单'))
      } finally {
        cancelInFlightRef.current = false
        setTicketBusy(false)
      }
    }

    async function handleReconcileRetry() {
      if (!rpc || !pendingRetry?.uncertain || retryReconcileInFlightRef.current || retryInFlightRef.current) return
      retryReconcileInFlightRef.current = true
      setPendingRetry((prev) => (prev ? { ...prev, reconciling: true } : prev))
      setRetryError(null)
      try {
        const result = await reconcileTicketWrite(rpc, pendingRetry.callRef)
        if (result.status === 'found') {
          setPendingRetry(null)
          setRetryOpen(false)
          setRetriedTicket(result.ticket)
          onRefresh()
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
        retryReconcileInFlightRef.current = false
      }
    }

    async function handleRetry() {
      if (!rpc || retryInFlightRef.current || retryReconcileInFlightRef.current || ticketBusy || !terminal) return
      if (pendingRetry?.uncertain && !pendingRetry.reconciled) {
        setRetryError('请先刷新，查看工单是否已创建。')
        return
      }

      retryInFlightRef.current = true
      setTicketBusy(true)
      setRetryError(null)
      let preparedPayload: PendingTicketWrite | null = pendingRetry?.uncertain ? pendingRetry : null
      try {
        if (!preparedPayload) {
          const full = await getTicket(rpc, ticket.ticket_id)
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
          const callRef = createCallRef()
          const payload = buildRetryTicketInput(full, {}, callRef)
          preparedPayload = {
            payload,
            callRef,
            uncertain: false,
            reconciled: false,
            reconciling: false,
            error: null,
          }
        }
        const created = await createTicket(rpc, preparedPayload.payload)
        setPendingRetry(null)
        setRetryOpen(false)
        setRetriedTicket(created)
        onRefresh()
      } catch (err) {
        const uncertain = isUncertainWriteError(err)
        if (uncertain && preparedPayload) {
          setPendingRetry({
            ...preparedPayload,
            uncertain: true,
            reconciled: false,
            reconciling: false,
            error: `${botErrorMessage(err, '重新派发工单')}请先刷新，查看工单是否已创建。`,
          })
          setRetryError(null)
        } else {
          setPendingRetry(null)
          setRetryError(botErrorMessage(err, '重新派发工单'))
        }
      } finally {
        retryInFlightRef.current = false
        setTicketBusy(false)
      }
    }

    const retriedStatus = retriedTicket ? ticketStatusBadge(retriedTicket) : null

    return (
      <Card>
        <View className="flex-row items-start justify-between gap-2">
          <View className="min-w-0 flex-1">
            <Text className="text-sm font-medium text-foreground">{ticket.title}</Text>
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
            onPress={() => router.push(`/ticket/${ticket.ticket_id}` as never)}
          >
            <Text>查看结果与日志</Text>
          </Button>
          {ticket.state === 'open' ? (
            <Button variant="danger" size="sm" onPress={() => void handleCancel()} disabled={ticketBusy || !rpc}>
              <Text>{ticketBusy ? '取消中…' : '取消工单'}</Text>
            </Button>
          ) : null}
          {terminal ? (
            <Button
              variant="ghost"
              size="sm"
              onPress={() => {
                setRetryOpen((v) => (pendingRetry?.uncertain ? true : !v))
                if (!pendingRetry?.uncertain) setRetryError(null)
              }}
              disabled={ticketBusy || !rpc}
            >
              <Text>{pendingRetry?.uncertain ? '查看重试进度' : '重新派发'}</Text>
            </Button>
          ) : null}
        </View>

        {terminal && (retryOpen || pendingRetry?.uncertain) ? (
          <View className="gap-2 rounded-control border border-border bg-surface-muted p-3">
            <Text className="text-sm font-medium text-foreground">确认创建一张新工单？</Text>
            <Text className="text-xs text-secondary">
              将使用原工单内容重新派发至「
              {ticketNode.kind === 'matched' ? ticketNode.label : ticket.target_node.slice(0, 12)} · {ticket.agent} ·{' '}
              {ticket.cwd}」，不会修改旧工单，也不会离开当前对话。
            </Text>
            {ticketTargetCheck.needsNodeRefresh && onRefreshNodes ? (
              <View className="gap-1.5">
                <Text className="text-xs text-warning">{ticketTargetCheck.error}</Text>
                <Button variant="secondary" size="sm" onPress={onRefreshNodes} disabled={nodesLoading}>
                  <Text>{nodesLoading ? '刷新中…' : '刷新节点列表'}</Text>
                </Button>
              </View>
            ) : null}
            {pendingRetry?.uncertain && pendingRetry.error ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{pendingRetry.error}</Text>
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => void handleReconcileRetry()}
                  disabled={pendingRetry.reconciling || ticketBusy}
                >
                  <Text>{pendingRetry.reconciling ? '正在检查…' : '刷新状态'}</Text>
                </Button>
              </AlertPanel>
            ) : null}
            {retryError ? <Text className="text-xs text-danger">{retryError}</Text> : null}
            <View className="flex-row flex-wrap justify-end gap-2">
              {!pendingRetry?.uncertain ? (
                <Button variant="secondary" size="sm" onPress={() => setRetryOpen(false)} disabled={ticketBusy}>
                  <Text>取消</Text>
                </Button>
              ) : null}
              <Button
                size="sm"
                onPress={() => void handleRetry()}
                disabled={
                  ticketBusy ||
                  Boolean(pendingRetry?.reconciling) ||
                  Boolean(pendingRetry?.uncertain && !pendingRetry.reconciled)
                }
              >
                <Text>
                  {ticketBusy
                    ? '派发中…'
                    : pendingRetry?.uncertain
                      ? '重试派发'
                      : '确认派发新工单'}
                </Text>
              </Button>
            </View>
          </View>
        ) : null}
      </Card>
    )
  }

  // Pending proposal: editable fields + resolved target summary + explicit confirm/dismiss.
  const blocker = validateDispatchDraft(draft, nodes)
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
        <Text className="text-sm font-medium text-foreground">待确认工单草稿</Text>
        <Text className={`text-xs font-medium ${decisionState.uncertain ? 'text-warning' : 'text-info'}`}>
          {decisionState.uncertain ? '确认中' : '待确认'}
        </Text>
      </View>

      <View className="gap-2">
        <Text className="text-xs text-secondary">标题</Text>
        <Input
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
          setDraft((prev) => ({ ...prev, target_node }))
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
            setDraft((prev) => ({ ...prev, agent }))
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
        <Input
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
        <Textarea
          value={draft.prompt}
          onChangeText={(prompt) => {
            if (fieldsLocked) return
            setValidationError(null)
            setDraft((prev) => ({ ...prev, prompt }))
          }}
          editable={!fieldsLocked}
        />
      </View>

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
              <Text>{decisionState.reconciling ? '正在检查…' : '刷新状态'}</Text>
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
                ? '重试派发'
                : '确认并派发'}
          </Text>
        </Button>
      </View>
    </ApprovalPanel>
  )
}
