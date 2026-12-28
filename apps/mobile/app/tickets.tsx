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
  createCallRef,
  isBotAgent,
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
  createTicket,
  listTickets,
  type TicketCreateInput,
  type TicketState,
  type TicketSummary,
} from '@vibeface/client/tickets.ts'
import { router, useFocusEffect } from 'expo-router'
import { ListChecks } from 'lucide-react-native'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const FILTERS = [
  { value: 'all' as const, label: '全部' },
  { value: 'open' as const, label: '进行中' },
  { value: 'finished' as const, label: '已完成' },
  { value: 'cancelled' as const, label: '已取消' },
]

const toneClass: Record<ReturnType<typeof ticketStatusBadge>['tone'], string> = {
  info: 'text-info',
  success: 'text-success',
  danger: 'text-danger',
  warning: 'text-warning',
  neutral: 'text-secondary',
}

export default function TicketsScreen() {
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
  const [targetNode, setTargetNode] = useState<string | null>(null)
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

  // Clear all network-scoped state immediately when switching networks.
  useEffect(() => {
    reqSeq.current += 1
    setTickets([])
    setNodes([])
    setError(null)
    setTargetNode(null)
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

  const hasTicketsRef = useRef(false)
  hasTicketsRef.current = tickets.length > 0

  useFocusEffect(
    useCallback(() => {
      if (ready) void refresh(hasTicketsRef.current)
    }, [ready, refresh]),
  )

  const agentOptions = useMemo(
    () => BOT_AGENTS.map((id: BotAgent) => ({ value: id as string, label: BOT_AGENT_LABELS[id] })),
    [],
  )

  const resolvedTarget = useMemo(() => resolveTargetNode(targetNode, nodes), [targetNode, nodes])
  const createBlocker = validateDispatchDraft(
    {
      title,
      prompt,
      cwd,
      target_node: targetNode,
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
      const [result, nList] = await Promise.all([
        reconcileTicketWrite(rpc, pendingCreate.callRef),
        listNodes(rpc),
      ])
      if (activeNetworkRef.current !== startNetwork || !ready.isCurrent()) return
      setNodes(nList)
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

  async function onCreate() {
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
            target_node: targetNode?.trim() || undefined,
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
    <SafeAreaView edges={['left', 'right']} className="flex-1 bg-background">
      <ScrollView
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
              onPress={() => setShowCreate((v) => (pendingCreate?.uncertain ? true : !v))}
            >
              <Text>{pendingCreate?.uncertain ? '派发进度' : showCreate ? '收起' : '新建工单'}</Text>
            </Button>
          </View>
        </View>

        <Segmented
          options={FILTERS}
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

        {showCreate || pendingCreate?.uncertain ? (
          <Card>
            <Text role="heading" className="text-base font-medium text-foreground">
              派发独立工单
            </Text>

            {pendingCreate?.uncertain && pendingCreate.error ? (
              <AlertPanel>
                <Text className="text-xs text-danger">{pendingCreate.error}</Text>
                <Button
                  variant="secondary"
                  size="sm"
                  onPress={() => void handleReconcileCreate()}
                  disabled={pendingCreate.reconciling || creating}
                >
                  <Text>{pendingCreate.reconciling ? '正在检查…' : '刷新状态'}</Text>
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
              value={title}
              onChangeText={(value) => {
                if (formLocked) return
                setCreateError(null)
                setTitle(value)
              }}
              editable={!formLocked}
            />

            <NodePicker
              label="目标节点（必选）"
              nodes={nodes}
              value={targetNode}
              onChange={(next) => {
                if (formLocked) return
                setCreateError(null)
                setTargetNode(next)
              }}
              disabled={formLocked}
              refreshing={loading}
              onRefreshNodes={() => void refresh()}
            />

            <View className="gap-2">
              <Text className="text-sm font-medium text-foreground">执行代理</Text>
              <Segmented
                options={agentOptions}
                value={agent}
                onChange={(next) => {
                  if (formLocked) return
                  setCreateError(null)
                  setAgent(next)
                }}
                disabled={formLocked}
              />
              {!isBotAgent(agent.trim()) ? (
                <Text className="text-xs text-danger">请选择有效的执行代理（Codex、Claude Code 或 Antigravity）。</Text>
              ) : null}
            </View>

            <Input
              placeholder="模型（可选，留空用节点默认）"
              value={model}
              onChangeText={(value) => {
                if (formLocked) return
                setCreateError(null)
                setModel(value)
              }}
              editable={!formLocked}
            />

            <Input
              placeholder="工作目录（绝对路径，如 /Users/name/repo 或 C:\work\repo）"
              value={cwd}
              onChangeText={(value) => {
                if (formLocked) return
                setCreateError(null)
                setCwd(value)
              }}
              editable={!formLocked}
            />

            <Textarea
              placeholder="任务说明"
              value={prompt}
              onChangeText={(value) => {
                if (formLocked) return
                setCreateError(null)
                setPrompt(value)
              }}
              editable={!formLocked}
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
                代理：{agent || '未选择'} · 目录：{cwd || '未填写'}
              </Text>
            </View>

            <Text className="text-xs text-secondary">
              {pendingCreate?.uncertain
                ? pendingCreate.reconciled
                  ? '暂时没看到这张工单，重试时会沿用原来的内容和编号。'
                  : '内容已保留，请先刷新状态。'
                : createBlocker ?? ''}
            </Text>

            <Button
              onPress={() => void onCreate()}
              disabled={
                creating ||
                Boolean(pendingCreate?.reconciling) ||
                (pendingCreate?.uncertain ? !pendingCreate.reconciled : Boolean(createBlocker))
              }
            >
              <Text>
                {creating ? '派发中…' : pendingCreate?.uncertain ? '重试派发' : '创建并派发'}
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
          <Empty title="暂无工单" glyph={<ListChecks size={22} />} />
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
