import { changeAgent, changeTarget } from '@vibeface/client/execution-target.ts'
import { ProjectPicker } from '@/features/bots/project-picker'
import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Input } from '@/components/arc/input'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card, Empty } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { NodePicker } from '@/features/bots/node-picker'
import {
  BOT_AGENTS,
  BOT_AGENT_LABELS,
  botErrorMessage,
  isBotAgent,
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
  createTicketScope,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  ticketCopy,
  ticketFilterOptions,
  ticketSubmissionStore,
  toTicketSubmissionConnection,
} from '@vibeface/client/ticket-submission.ts'
import {
  listTickets,
  type TicketState,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { router, useFocusEffect } from 'expo-router'
import { ListChecks } from 'lucide-react-native'
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const toneClass: Record<ReturnType<typeof ticketStatusBadge>['tone'], string> = {
  info: 'text-info',
  success: 'text-success',
  danger: 'text-danger',
  warning: 'text-warning',
  neutral: 'text-secondary',
}

export default function TicketsScreen() {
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
  const [targetNode, setTargetNode] = useState<string | null>(null)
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
        const [tList, nList] = await Promise.all([
          listTickets(rpc, { state: filter === 'all' ? undefined : filter, limit: 100 }),
          listNodes(rpc),
        ])
        if (current !== reqSeq.current || activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
        setTickets(tList)
        setNodes(nList)
        setError(null)
      } catch (err) {
        if (current !== reqSeq.current || activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
        setError(botErrorMessage(err, background ? '刷新工单列表' : '读取工单列表'))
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
    setTargetNode(null)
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

  const hasTicketsRef = useRef(false)
  hasTicketsRef.current = tickets.length > 0

  useFocusEffect(
    useCallback(() => {
      if (ready) void refresh(hasTicketsRef.current)
    }, [ready, refresh]),
  )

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

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )

  const resolvedTarget = useMemo(() => resolveTargetNode(displayTargetNode, nodes), [displayTargetNode, nodes])
  const createBlocker = validateDispatchDraft(
    {
      title: displayTitle,
      prompt: displayPrompt,
      cwd: displayCwd,
      target_node: displayTargetNode,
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

  async function onCreate() {
    if (!ready || !submissionScope || !submissionConnection) {
      setCreateError(ticketCopy.offlineSubmit)
      return
    }
    if (submissionBusy) return

    if (submission.kind === 'uncertain' && !canResubmit) {
      setCreateError(ticketCopy.needReconcile)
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
            target_node: targetNode?.trim() || undefined,
            agent: agent.trim(),
            ...(model.trim() ? { model: model.trim() } : {}),
          }
        : null,
      { actionLabel: ticketCopy.createTicket },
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
    <SafeAreaView edges={['left', 'right']} style={{ flex: 1 }}>
      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        className="flex-1 px-4"
        contentContainerClassName="gap-4 pb-10 pt-3"
        keyboardShouldPersistTaps="handled"
      >
        <View className="flex-row items-center justify-between gap-2">
          <Text className="min-w-0 flex-1 text-xs text-secondary">
            无需 Bot 也能直接派发与管理所有共享工单
          </Text>
          <View className="flex-row gap-2">
            <Button variant="ghost" size="sm" onPress={() => void refresh()} disabled={loading}>
              <Text>刷新</Text>
            </Button>
            <Button
              size="sm"
              onPress={() => setShowCreate((v) => (guarded ? true : !v))}
            >
              <Text>{guarded ? '派发进度' : showCreate ? '收起' : ticketCopy.newTicket}</Text>
            </Button>
          </View>
        </View>

        <Segmented
          options={[...ticketFilterOptions]}
          value={filter}
          onChange={(v) => setFilter(v as 'all' | TicketState)}
        />

        {error ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{tickets.length > 0 ? `刷新失败：${error}` : error}</Text>
            <Button variant="secondary" size="sm" onPress={() => void refresh()}>
              <Text>重试刷新</Text>
            </Button>
          </AlertPanel>
        ) : null}

        {createdTicket && createdStatus ? (
          <AlertPanel>
            <View className="flex-row items-center justify-between gap-2">
              <Text className="min-w-0 flex-1 text-xs font-medium text-success">
                工单已派发：{createdTicket.title}
              </Text>
              <Text className={`text-xs font-medium ${toneClass[createdStatus.tone]}`}>
                {createdStatus.label}
              </Text>
            </View>
            <Button
              variant="secondary"
              size="sm"
              onPress={() => router.push(`/ticket/${createdTicket.ticket_id}` as never)}
            >
              <Text>查看工单详情</Text>
            </Button>
          </AlertPanel>
        ) : null}

        {showCreate || guarded ? (
          <Card>
            <Text role="heading" className="text-base font-medium text-foreground">
              派发独立工单
            </Text>

            {submission.kind === 'uncertain' ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{submission.message}</Text>
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => void handleReconcileCreate()}
                  disabled={!canReconcile || submissionBusy}
                >
                  <Text>{reconciling ? ticketCopy.checking : ticketCopy.refreshStatus}</Text>
                </Button>
              </AlertPanel>
            ) : null}

            {createError ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{createError}</Text>
              </AlertPanel>
            ) : null}

            <Input
              placeholder="工单标题"
              value={displayTitle}
              onChangeText={(value) => {
                if (guarded) return
                setCreateError(null)
                setTitle(value)
              }}
              editable={!guarded}
            />

            <NodePicker
              label="目标节点（必选）"
              nodes={nodes}
              value={displayTargetNode}
              onChange={(next) => {
                if (guarded) return
                setCreateError(null)
                const updated = changeTarget({ target_node: targetNode, cwd, agent, model }, next, nodes)
                setTargetNode(next)
                setCwd(updated.cwd)
                setAgent(updated.agent)
                setModel(updated.model)
              }}
              disabled={guarded}
              refreshing={loading}
              onRefreshNodes={() => void refresh()}
            />

            <View className="gap-2">
              <Text className="text-sm font-medium text-foreground">执行代理</Text>
              <Segmented
                options={agentOptions}
                value={displayAgent}
                onChange={(next) => {
                  if (guarded) return
                  setCreateError(null)
                  setModel(changeAgent({ agent, cwd, model }, next).model)
                  setAgent(next)
                }}
                disabled={guarded}
              />
              {!isBotAgent(displayAgent.trim()) ? (
                <Text className="text-xs text-danger">请选择有效的执行代理（Codex、Claude Code 或 Antigravity）。</Text>
              ) : null}
            </View>

            <Input
              placeholder="模型（可选，留空用节点默认）"
              value={displayModel}
              onChangeText={(value) => {
                if (guarded) return
                setCreateError(null)
                setModel(value)
              }}
              editable={!guarded}
            />

            <Input
              placeholder="工作目录（绝对路径，如 /Users/name/repo 或 C:\work\repo）"
              value={displayCwd}
              onChangeText={(value) => {
                if (guarded) return
                setCreateError(null)
                setCwd(value)
              }}
              editable={!guarded}
            />

            <ProjectPicker key={displayTargetNode} nodes={nodes} target={displayTargetNode} cwd={displayCwd}
              disabled={guarded} onSelect={path => { setCreateError(null); setCwd(path) }} />

            <Textarea
              placeholder="任务说明"
              value={displayPrompt}
              onChangeText={(value) => {
                if (guarded) return
                setCreateError(null)
                setPrompt(value)
              }}
              editable={!guarded}
            />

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
                代理：{displayAgent || '未选择'} · 目录：{displayCwd || '未填写'}
              </Text>
            </View>

            <Text className="text-xs text-secondary">
              {creating
                ? ticketCopy.createLocked
                : submission.kind === 'uncertain'
                  ? submission.phase === 'ready_to_resubmit'
                    ? ticketCopy.unseenWillReuse
                    : ticketCopy.lockedNeedRefresh
                  : createBlocker ?? ''}
            </Text>

            <Button
              onPress={() => void onCreate()}
              disabled={
                !ready ||
                submissionBusy ||
                (submission.kind === 'uncertain' ? !canResubmit : Boolean(createBlocker))
              }
            >
              <Text>
                {creating ? ticketCopy.dispatching : submission.kind === 'uncertain' ? ticketCopy.retryDispatch : ticketCopy.createAndDispatch}
              </Text>
            </Button>
          </Card>
        ) : null}

        {loading && tickets.length === 0 ? (
          <View className="gap-3">
            <Skeleton className="h-20 rounded-panel" />
            <Skeleton className="h-20 rounded-panel" />
          </View>
        ) : tickets.length === 0 ? (
          <Empty title={ticketCopy.emptyTickets} glyph={<ListChecks size={22} />} />
        ) : (
          tickets.map((ticket) => {
            const status = ticketStatusBadge(ticket)
            const target = resolveTargetNode(ticket.target_node, nodes)
            return (
              <Pressable
                key={ticket.ticket_id}
                onPress={() => router.push(`/ticket/${ticket.ticket_id}` as never)}
              >
                <Card>
                  <View className="flex-row items-center justify-between gap-2">
                    <Text className="min-w-0 flex-1 text-base font-medium text-foreground">
                      {ticket.title}
                    </Text>
                    <Text className={`text-xs font-medium ${toneClass[status.tone]}`}>{status.label}</Text>
                  </View>
                  <Text className="text-xs text-muted">
                    {ticket.agent} · 节点 {target.kind === 'matched' ? target.label : ticket.target_node.slice(0, 10)} ·{' '}
                    {ticket.cwd}
                  </Text>
                </Card>
              </Pressable>
            )
          })
        )}
      </ScrollView>
    </SafeAreaView>
  )
}
