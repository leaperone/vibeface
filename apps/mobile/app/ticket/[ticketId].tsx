import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { NodePicker } from '@/features/bots/node-picker'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  buildRetryTicketInput,
  isBotAgent,
  isTicketTerminal,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
  type BotAgent,
} from '@vibeface/client/bots.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { listNodes, type NodeInfo } from '@vibeface/client/nodes.ts'
import {
  IDLE_TICKET_SUBMISSION,
  canExplicitReconcile,
  canManualResubmit,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  ticketCopy,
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
import { router, useFocusEffect, useLocalSearchParams } from 'expo-router'
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const toneClass: Record<ReturnType<typeof ticketStatusBadge>['tone'], string> = {
  info: 'text-info',
  success: 'text-success',
  danger: 'text-danger',
  warning: 'text-warning',
  neutral: 'text-secondary',
}

export default function TicketDetailScreen() {
  const { ticketId } = useLocalSearchParams<{ ticketId: string }>()
  const { ready, displayScope } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const activeNetworkId = networkId ?? displayScope?.network_id ?? null
  const scopeKey = `${activeNetworkId ?? 'offline'}:${ticketId ?? ''}`

  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [loading, setLoading] = useState(false)
  const [syncing, setSyncing] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const [retryOpen, setRetryOpen] = useState(false)
  const [retryTitle, setRetryTitle] = useState('')
  const [retryPrompt, setRetryPrompt] = useState('')
  const [retryCwd, setRetryCwd] = useState('')
  const [retryTargetNode, setRetryTargetNode] = useState<string | null>(null)
  const [retryAgent, setRetryAgent] = useState<string>('')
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
    () => (activeNetworkId && ticketId ? ticketRetryScope(activeNetworkId, ticketId) : null),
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
      if (!ready || !ticketId) return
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
    if (!ready || !ticketId) return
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
  }, [ready, load, ticketId])

  useFocusEffect(
    useCallback(() => {
      if (ready && ticketId) void load(hasDetailRef.current)
    }, [ready, ticketId, load]),
  )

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

  function openRetry() {
    if (guarded) {
      setRetryOpen(true)
      return
    }
    if (!detail || !isTicketTerminal(detail)) return
    setRetryTitle(detail.title)
    setRetryPrompt(detail.prompt)
    setRetryCwd(detail.cwd)
    setRetryTargetNode(detail.target_node)
    // Preserve original agent without silently coercing invalid values to codex.
    setRetryAgent(detail.agent)
    setRetryModel(detail.model ?? '')
    setRetryError(null)
    setRetryOpen(true)
  }

  async function onLoadLogs() {
    if (!ready || !ticketId || busy) return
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
    if (!ready || !ticketId || busy || detail?.state !== 'open') return
    const startScope = `${ready.principal.network_id}:${ticketId}`
    const seq = ++actionSeq.current
    setBusy(true)
    setError(null)
    try {
      const updated = await cancelTicket(rpc, ticketId, 'cancelled from mobile')
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setDetail(updated)
    } catch (err) {
      if (seq !== actionSeq.current || activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setError(botErrorMessage(err, '取消工单'))
    } finally {
      if (seq === actionSeq.current) setBusy(false)
    }
  }

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )

  const retryBlocker = validateDispatchDraft(
    {
      title: displayRetryTitle,
      prompt: displayRetryPrompt,
      cwd: displayRetryCwd,
      target_node: displayRetryTargetNode,
      agent: displayRetryAgent,
      model: displayRetryModel.trim() || null,
    },
    nodes,
  )

  const retryFormLocked = busy || guarded

  async function handleReconcileRetry() {
    if (!ready || !ticketId || !submissionScope || !submissionConnection || !canReconcile || busy) return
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

  async function onConfirmRetry() {
    if (!ready || !ticketId || !submissionScope || !submissionConnection) {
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
          target_node: retryTargetNode ?? undefined,
          agent: retryAgent,
          model: retryModel.trim(),
        })
      } catch (err) {
        setRetryError(botErrorMessage(err, '重新派发工单'))
        return
      }
    }

    const result = await ticketSubmissionStore.submit(
      submissionScope,
      submissionConnection,
      initialInput,
      { actionLabel: '重新派发工单' },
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
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        className="flex-1 px-4"
        contentContainerClassName="gap-4 pb-10 pt-3"
        keyboardShouldPersistTaps="handled"
      >
        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{detail ? `刷新失败：${error}` : error}</Text>
            <Button variant="secondary" size="sm" onPress={() => void load()}>
              <Text>重试刷新</Text>
            </Button>
          </AlertPanel>
        ) : null}

        {retriedTicket && retriedStatus ? (
          <AlertPanel>
            <View className="flex-row items-center justify-between gap-2">
              <Text className="min-w-0 flex-1 text-xs font-medium text-success">
                已派发新的重试工单：{retriedTicket.title}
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

        {(loading || syncing) && !detail ? (
          <View className="gap-2">
            {syncing ? <Text role="status" className="text-sm text-secondary">{ticketCopy.syncingTicket}</Text> : null}
            <Skeleton className="h-32 rounded-panel" />
          </View>
        ) : detail && status ? (
          <Card>
            <View className="flex-row items-start justify-between gap-2">
              <Text role="heading" className="min-w-0 flex-1 text-lg font-medium text-foreground">
                {detail.title}
              </Text>
              <Text className={`text-xs font-medium ${toneClass[status.tone]}`}>{status.label}</Text>
            </View>
            <Text className="text-xs text-muted">
              节点：{resolvedNode?.kind === 'matched' ? resolvedNode.label : detail.target_node.slice(0, 12)} · 代理：
              {detail.agent}
              {detail.model ? ` (${detail.model})` : ''} · {detail.cwd}
            </Text>
            <View className="gap-1">
              <Text className="text-xs text-secondary">任务说明</Text>
              <Text className="text-sm text-foreground">{detail.prompt}</Text>
            </View>
            {detail.result_text ? (
              <View className="gap-1">
                <Text className="text-xs text-secondary">执行结果</Text>
                <Text className="text-sm text-secondary">{detail.result_text}</Text>
              </View>
            ) : null}
            {detail.failure_reason ? (
              <AlertPanel>
                <Text className="text-xs text-danger">失败说明：{detail.failure_reason}</Text>
              </AlertPanel>
            ) : null}
            {detail.cancel_reason ? (
              <AlertPanel>
                <Text className="text-xs text-warning">取消说明：{detail.cancel_reason}</Text>
              </AlertPanel>
            ) : null}
            <View className="flex-row flex-wrap gap-2">
              <Button variant="ghost" size="sm" onPress={() => void load()} disabled={loading || busy}>
                <Text>刷新</Text>
              </Button>
              <Button variant="secondary" size="sm" onPress={() => void onLoadLogs()} disabled={busy}>
                <Text>拉取日志</Text>
              </Button>
              {detail.state === 'open' ? (
                <Button variant="danger" size="sm" onPress={() => void onCancel()} disabled={busy}>
                  <Text>取消工单</Text>
                </Button>
              ) : null}
              {terminal || guarded ? (
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => (retryOpen && !guarded ? setRetryOpen(false) : openRetry())}
                  disabled={busy || submissionBusy}
                >
                  <Text>{guarded ? ticketCopy.viewRetryProgress : ticketCopy.retryAgain}</Text>
                </Button>
              ) : null}
            </View>
          </Card>
        ) : null}

        {(terminal && retryOpen) || guarded ? (
          <Card>
            <Text role="heading" className="text-base font-medium text-foreground">
              确认重新派发
            </Text>
            <Text className="text-xs text-secondary">将创建全新工单，原工单记录保持不变。</Text>
            {submission.kind === 'uncertain' ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{submission.message}</Text>
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => void handleReconcileRetry()}
                  disabled={!canReconcile || busy || submissionBusy}
                >
                  <Text>{reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}</Text>
                </Button>
              </AlertPanel>
            ) : null}
            {retryError ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{retryError}</Text>
              </AlertPanel>
            ) : null}
            <Input
              placeholder="标题"
              value={displayRetryTitle}
              onChangeText={(value) => {
                if (retryFormLocked) return
                setRetryError(null)
                setRetryTitle(value)
              }}
              editable={!retryFormLocked}
            />
            <NodePicker
              label="目标节点（必选）"
              nodes={nodes}
              value={displayRetryTargetNode}
              onChange={(next) => {
                if (retryFormLocked) return
                setRetryError(null)
                setRetryTargetNode(next)
              }}
              disabled={retryFormLocked}
              refreshing={loading}
              onRefreshNodes={() => void load()}
            />
            <View className="gap-2">
              <Text className="text-sm font-medium text-foreground">执行代理</Text>
              <Segmented
                options={agentOptions}
                value={displayRetryAgent}
                onChange={(next) => {
                  if (retryFormLocked) return
                  setRetryError(null)
                  setRetryAgent(next)
                }}
                disabled={retryFormLocked}
              />
              {!isBotAgent(displayRetryAgent.trim()) ? (
                <Text className="text-xs text-danger">
                  当前代理「{displayRetryAgent || '未设置'}」不受支持，请改选 Codex、Claude Code 或 Antigravity。
                </Text>
              ) : null}
            </View>
            <Input
              placeholder="模型（可选）"
              value={displayRetryModel}
              onChangeText={(value) => {
                if (retryFormLocked) return
                setRetryError(null)
                setRetryModel(value)
              }}
              editable={!retryFormLocked}
            />
            <Input
              placeholder="工作目录（绝对路径，如 /Users/name/repo 或 C:\work\repo）"
              value={displayRetryCwd}
              onChangeText={(value) => {
                if (retryFormLocked) return
                setRetryError(null)
                setRetryCwd(value)
              }}
              editable={!retryFormLocked}
            />
            <Textarea
              placeholder="任务说明"
              value={displayRetryPrompt}
              onChangeText={(value) => {
                if (retryFormLocked) return
                setRetryError(null)
                setRetryPrompt(value)
              }}
              editable={!retryFormLocked}
            />
            <Text className="text-xs text-secondary">
              {retrying
                ? ticketCopy.retryLocked
                : submission.kind === 'uncertain'
                  ? submission.phase === 'ready_to_resubmit'
                    ? ticketCopy.unseenWillReuse
                    : ticketCopy.lockedNeedRefresh
                  : retryBlocker ?? ''}
            </Text>
            <View className="flex-row flex-wrap justify-end gap-2">
              {!guarded ? (
                <Button variant="secondary" size="sm" onPress={() => setRetryOpen(false)} disabled={busy || submissionBusy}>
                  <Text>取消</Text>
                </Button>
              ) : null}
              <Button
                size="sm"
                onPress={() => void onConfirmRetry()}
                disabled={
                  !ready ||
                  busy ||
                  submissionBusy ||
                  (submission.kind === 'uncertain' ? !canResubmit : Boolean(retryBlocker))
                }
              >
                <Text>
                  {retrying
                    ? ticketCopy.dispatching
                    : submission.kind === 'uncertain'
                      ? ticketCopy.retryDispatch
                      : ticketCopy.confirmRetry}
                </Text>
              </Button>
            </View>
          </Card>
        ) : null}

        {logs && detail ? (
          <Card>
            <Text className="text-sm font-medium text-foreground">执行节点日志</Text>
            <Text className="font-mono text-xs text-secondary">
              {logs.lines.length === 0
                ? '（暂无日志输出）'
                : logs.lines.map((line) => `[${line.stream}] ${line.text}`).join('\n')}
            </Text>
          </Card>
        ) : null}
      </ScrollView>
    </SafeAreaView>
  )
}
