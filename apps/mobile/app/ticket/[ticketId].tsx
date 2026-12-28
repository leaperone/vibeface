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
  createCallRef,
  isBotAgent,
  isTicketTerminal,
  isUncertainWriteError,
  reconcileTicketWrite,
  resolveTargetNode,
  ticketStatusBadge,
  validateDispatchDraft,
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
import { router, useFocusEffect, useLocalSearchParams } from 'expo-router'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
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
  const { ready } = useDevice()
  const networkId = ready?.principal.network_id ?? null
  const scopeKey = `${networkId ?? 'offline'}:${ticketId ?? ''}`

  const [detail, setDetail] = useState<TicketDetail | null>(null)
  const [nodes, setNodes] = useState<NodeInfo[]>([])
  const [logs, setLogs] = useState<TicketLogsResponse | null>(null)
  const [loading, setLoading] = useState(false)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const [retryOpen, setRetryOpen] = useState(false)
  const [retryTitle, setRetryTitle] = useState('')
  const [retryPrompt, setRetryPrompt] = useState('')
  const [retryCwd, setRetryCwd] = useState('')
  const [retryTargetNode, setRetryTargetNode] = useState<string | null>(null)
  const [retryAgent, setRetryAgent] = useState<string>('')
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
      if (!ready || !ticketId) return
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
    if (!ready || !ticketId) return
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
  }, [ready, load, scopeKey, ticketId])

  const hasDetailRef = useRef(false)
  hasDetailRef.current = Boolean(detail)

  useFocusEffect(
    useCallback(() => {
      if (ready && ticketId) void load(hasDetailRef.current)
    }, [ready, ticketId, load]),
  )

  function openRetry() {
    if (!detail || !isTicketTerminal(detail)) return
    if (pendingRetry?.uncertain) {
      setRetryOpen(true)
      return
    }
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
    if (!ready || !ticketId || actionInFlightRef.current || busy) return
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
    if (!ready || !ticketId || actionInFlightRef.current || busy || detail?.state !== 'open') return
    const startScope = scopeKey
    actionInFlightRef.current = true
    setBusy(true)
    setError(null)
    try {
      const updated = await cancelTicket(rpc, ticketId, 'cancelled from mobile')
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

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )

  const retryBlocker = validateDispatchDraft(
    {
      title: retryTitle,
      prompt: retryPrompt,
      cwd: retryCwd,
      target_node: retryTargetNode,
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
      const [result, nList] = await Promise.all([
        reconcileTicketWrite(rpc, pendingRetry.callRef),
        listNodes(rpc),
      ])
      if (activeScopeRef.current !== startScope || !ready.isCurrent()) return
      setNodes(nList)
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

  async function onConfirmRetry() {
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
              target_node: retryTargetNode ?? undefined,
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
          error: `${botErrorMessage(err, '重新派发工单')}请先刷新，查看工单是否已创建。`,
        })
        setRetryError(null)
      } else {
        setPendingRetry(null)
        setRetryError(botErrorMessage(err, '重新派发工单'))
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
    <SafeAreaView edges={['left', 'right', 'bottom']} className="flex-1 bg-background">
      <ScrollView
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

        {loading && !detail ? (
          <Skeleton className="h-32 rounded-panel" />
        ) : detail && status ? (
          <>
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
                {terminal ? (
                  <Button
                    variant="secondary"
                    size="sm"
                    onPress={() => (retryOpen && !pendingRetry?.uncertain ? setRetryOpen(false) : openRetry())}
                    disabled={busy}
                  >
                    <Text>{pendingRetry?.uncertain ? '查看重试进度' : '重新派发'}</Text>
                  </Button>
                ) : null}
              </View>
            </Card>

            {terminal && (retryOpen || pendingRetry?.uncertain) ? (
              <Card>
                <Text role="heading" className="text-base font-medium text-foreground">
                  确认重新派发
                </Text>
                <Text className="text-xs text-secondary">将创建全新工单，原工单记录保持不变。</Text>
                {pendingRetry?.uncertain && pendingRetry.error ? (
                  <AlertPanel>
                    <Text className="text-xs text-danger">{pendingRetry.error}</Text>
                    <Button
                      variant="secondary"
                      size="sm"
                      onPress={() => void handleReconcileRetry()}
                      disabled={pendingRetry.reconciling || busy}
                    >
                      <Text>{pendingRetry.reconciling ? '正在检查…' : '刷新状态'}</Text>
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
                  value={retryTitle}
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
                  value={retryTargetNode}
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
                    value={retryAgent}
                    onChange={(next) => {
                      if (retryFormLocked) return
                      setRetryError(null)
                      setRetryAgent(next)
                    }}
                    disabled={retryFormLocked}
                  />
                  {!isBotAgent(retryAgent.trim()) ? (
                    <Text className="text-xs text-danger">
                      当前代理「{retryAgent || '未设置'}」不受支持，请改选 Codex、Claude Code 或 Antigravity。
                    </Text>
                  ) : null}
                </View>
                <Input
                  placeholder="模型（可选）"
                  value={retryModel}
                  onChangeText={(value) => {
                    if (retryFormLocked) return
                    setRetryError(null)
                    setRetryModel(value)
                  }}
                  editable={!retryFormLocked}
                />
                <Input
                  placeholder="工作目录（绝对路径，如 /Users/name/repo 或 C:\work\repo）"
                  value={retryCwd}
                  onChangeText={(value) => {
                    if (retryFormLocked) return
                    setRetryError(null)
                    setRetryCwd(value)
                  }}
                  editable={!retryFormLocked}
                />
                <Textarea
                  placeholder="任务说明"
                  value={retryPrompt}
                  onChangeText={(value) => {
                    if (retryFormLocked) return
                    setRetryError(null)
                    setRetryPrompt(value)
                  }}
                  editable={!retryFormLocked}
                />
                <Text className="text-xs text-secondary">
                  {pendingRetry?.uncertain
                    ? pendingRetry.reconciled
                      ? '暂时没看到这张工单，重试时会沿用原来的内容和编号。'
                      : '内容已保留，请先刷新状态。'
                    : retryBlocker ?? ''}
                </Text>
                <View className="flex-row flex-wrap justify-end gap-2">
                  {!pendingRetry?.uncertain ? (
                    <Button variant="secondary" size="sm" onPress={() => setRetryOpen(false)} disabled={busy}>
                      <Text>取消</Text>
                    </Button>
                  ) : null}
                  <Button
                    size="sm"
                    onPress={() => void onConfirmRetry()}
                    disabled={
                      busy ||
                      Boolean(pendingRetry?.reconciling) ||
                      (pendingRetry?.uncertain ? !pendingRetry.reconciled : Boolean(retryBlocker))
                    }
                  >
                    <Text>
                      {busy
                        ? '派发中…'
                        : pendingRetry?.uncertain
                          ? '重试派发'
                          : '确认派发新工单'}
                    </Text>
                  </Button>
                </View>
              </Card>
            ) : null}

            {logs ? (
              <Card>
                <Text className="text-sm font-medium text-foreground">执行节点日志</Text>
                <Text className="font-mono text-xs text-secondary">
                  {logs.lines.length === 0
                    ? '（暂无日志输出）'
                    : logs.lines.map((line) => `[${line.stream}] ${line.text}`).join('\n')}
                </Text>
              </Card>
            ) : null}
          </>
        ) : null}
      </ScrollView>
    </SafeAreaView>
  )
}
