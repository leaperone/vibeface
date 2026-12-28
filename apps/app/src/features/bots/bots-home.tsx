import { Link } from '@tanstack/react-router'
import {
  resolveTargetNode,
  type BotSendIntent,
  type TicketDraft,
} from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import {
  emptyComposerState,
  emptyProposalDecisionState,
  emptyThreadState,
} from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Alert } from '@vibeface/uiarc/alert/alert.tsx'
import { Badge } from '@vibeface/uiarc/badge/badge.tsx'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { EmptyState } from '@vibeface/uiarc/empty-state/empty-state.tsx'
import SegmentedControl from '@vibeface/uiarc/segmented-control/segmented-control.tsx'
import { Skeleton } from '@vibeface/uiarc/skeleton/skeleton.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import {
  ArrowLeft,
  Bot,
  ChevronDown,
  ChevronUp,
  FilePlus2,
  KeyRound,
  ListChecks,
  Loader2,
  MessageSquare,
  Plus,
  RefreshCw,
  Send,
  SlidersHorizontal,
} from 'lucide-react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import { BotForm, type BotFormValues } from './bot-form'
import { ProposalCard } from './proposal-card'

const INTENT_OPTIONS = [
  { value: 'chat', label: '对话讨论' },
  { value: 'ticket', label: '生成工单草稿（不调模型）' },
]

const NEAR_BOTTOM_THRESHOLD_PX = 96

function formatTime(ms: number): string {
  if (!ms) return ''
  const date = new Date(ms)
  const now = new Date()
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate()
  const hh = String(date.getHours()).padStart(2, '0')
  const mm = String(date.getMinutes()).padStart(2, '0')
  if (sameDay) return `${hh}:${mm}`
  return `${date.getMonth() + 1}/${date.getDate()} ${hh}:${mm}`
}

export function BotsHome() {
  const { ready } = useDevice()
  const { state, store } = useBots()
  const [creating, setCreating] = useState(false)
  const [editingBotId, setEditingBotId] = useState<string | null>(null)
  const [mobileListOpen, setMobileListOpen] = useState(true)

  // Long chat scroll management state & refs.
  const timelineRef = useRef<HTMLDivElement | null>(null)
  const nearBottomRef = useRef(true)
  const positionedScopeRef = useRef<string | null>(null)
  const lastHeadIdRef = useRef<string | null>(null)
  const lastTailIdRef = useRef<string | null>(null)
  const lastPendingRef = useRef<string | null>(null)
  const prependAnchorRef = useRef<{
    scrollHeight: number
    scrollTop: number
    prevHeadId: string | null
  } | null>(null)
  const sendInFlightRef = useRef(false)
  const [isNearBottom, setIsNearBottom] = useState(true)
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false)

  // Clear local panel state on network switch so prior network forms never linger.
  useEffect(() => {
    setCreating(false)
    setEditingBotId(null)
    positionedScopeRef.current = null
    prependAnchorRef.current = null
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [state.networkId])

  // Close create form cleanly if reconciliation confirmed the bot was already created.
  useEffect(() => {
    if (creating && state.createState.reconciledBot) {
      setCreating(false)
      setMobileListOpen(false)
    }
  }, [creating, state.createState.reconciledBot])

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  const selectedBot = state.bots.find((b) => b.bot_id === state.selectedBotId) ?? null
  const threadState = selectedBot ? (state.threads[selectedBot.bot_id] ?? emptyThreadState()) : null
  const thread =
    threadState?.thread && selectedBot && threadState.thread.bot.bot_id === selectedBot.bot_id
      ? threadState.thread
      : null
  const activeBot = thread?.bot ?? selectedBot
  const composer = selectedBot ? (state.composers[selectedBot.bot_id] ?? emptyComposerState()) : emptyComposerState()
  const updateState = selectedBot ? state.updateStateByBot[selectedBot.bot_id] : undefined

  const threadScopeKey = activeBot ? `${state.networkId ?? 'offline'}:${activeBot.bot_id}` : null
  const messages = thread?.messages ?? []
  const firstMsgId = messages[0]?.message_id ?? null
  const lastMsgId = messages.length > 0 ? messages[messages.length - 1].message_id : null

  const scrollToLatest = useCallback((behavior: ScrollBehavior = 'auto') => {
    const el = timelineRef.current
    if (!el) return
    const prefersReduced =
      typeof window !== 'undefined' && window.matchMedia?.('(prefers-reduced-motion: reduce)').matches
    el.scrollTo({ top: el.scrollHeight, behavior: prefersReduced ? 'auto' : behavior })
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [])

  const handleTimelineScroll = useCallback(() => {
    const el = timelineRef.current
    if (!el) return
    const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight
    const near = distanceFromBottom <= NEAR_BOTTOM_THRESHOLD_PX
    nearBottomRef.current = near
    setIsNearBottom(near)
    if (near) setHasUnreadBelow(false)
  }, [])

  // Position on latest when opening a Bot, preserve position when prepending older pages,
  // and follow tail updates only when already near the bottom.
  useLayoutEffect(() => {
    const el = timelineRef.current
    if (!el || !threadScopeKey || !thread) return

    if (positionedScopeRef.current !== threadScopeKey) {
      el.scrollTop = el.scrollHeight
      positionedScopeRef.current = threadScopeKey
      nearBottomRef.current = true
      setIsNearBottom(true)
      setHasUnreadBelow(false)
      lastHeadIdRef.current = firstMsgId
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = thread.pending ?? null
      prependAnchorRef.current = null
      return
    }

    if (prependAnchorRef.current && firstMsgId !== prependAnchorRef.current.prevHeadId) {
      const delta = el.scrollHeight - prependAnchorRef.current.scrollHeight
      el.scrollTop = Math.max(0, prependAnchorRef.current.scrollTop + delta)
      const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight
      const near = distanceFromBottom <= NEAR_BOTTOM_THRESHOLD_PX
      nearBottomRef.current = near
      setIsNearBottom(near)
      prependAnchorRef.current = null
      lastHeadIdRef.current = firstMsgId
      return
    }

    const tailAdvanced =
      lastMsgId !== lastTailIdRef.current ||
      Boolean(thread.pending && thread.pending !== lastPendingRef.current)
    if (tailAdvanced) {
      if (nearBottomRef.current) {
        el.scrollTop = el.scrollHeight
        setHasUnreadBelow(false)
      } else {
        setHasUnreadBelow(true)
      }
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = thread.pending ?? null
    }
  }, [threadScopeKey, thread, firstMsgId, lastMsgId, messages.length, thread?.pending])

  async function handleLoadOlderMessages() {
    if (!activeBot || threadState?.loadingOlder) return
    const el = timelineRef.current
    if (el) {
      prependAnchorRef.current = {
        scrollHeight: el.scrollHeight,
        scrollTop: el.scrollTop,
        prevHeadId: firstMsgId,
      }
    }
    await store.loadOlderMessages(activeBot.bot_id)
  }

  async function handleCreateBot(values: BotFormValues) {
    const created = await store.createBot({
      name: values.name,
      instructions: values.instructions,
      memory: values.memory,
      project: values.project,
      agent: values.agent,
      model: values.model || null,
      target_node: values.target_node || null,
      cwd: values.cwd,
    })
    if (created) {
      setCreating(false)
      setMobileListOpen(false)
    }
  }

  async function handleUpdateBot(values: BotFormValues, revision?: string) {
    if (!activeBot) return
    const updated = await store.updateBot({
      bot_id: activeBot.bot_id,
      // Strictly forward the form's original base revision — never substitute latest remote revision.
      revision: revision ?? activeBot.revision,
      name: values.name,
      instructions: values.instructions,
      memory: values.memory,
      project: values.project,
      agent: values.agent,
      model: values.model || null,
      target_node: values.target_node || null,
      cwd: values.cwd,
    })
    if (updated) {
      setEditingBotId(null)
    }
  }

  async function submitComposerSend() {
    if (!selectedBot || sendInFlightRef.current || composer.sending || composer.reconciling) return
    if (composer.uncertain && !composer.reconciled) return
    if (!composer.uncertain && !composer.text.trim()) return
    sendInFlightRef.current = true
    try {
      const sent = await store.sendMessage(selectedBot.bot_id)
      if (sent) {
        scrollToLatest('smooth')
      }
    } finally {
      sendInFlightRef.current = false
    }
  }

  async function handleSend(event: React.FormEvent) {
    event.preventDefault()
    await submitComposerSend()
  }

  function handleKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault()
      void submitComposerSend()
    }
  }

  const resolvedDefaultNode = activeBot ? resolveTargetNode(activeBot.target_node, state.nodes) : null
  const composerLocked = composer.sending || composer.uncertain || composer.reconciling
  const canSendNow =
    state.connected &&
    !composer.sending &&
    !composer.reconciling &&
    (composer.uncertain ? composer.reconciled : Boolean(composer.text.trim()))

  return (
    <div className="flex h-full min-h-0 flex-col gap-4 lg:flex-row">
      {/* Left Bot list */}
      <section
        aria-label="长期 Bot 列表"
        className={`${
          mobileListOpen ? 'flex' : 'hidden'
        } min-h-0 w-full shrink-0 flex-col gap-3 rounded-panel border border-border bg-surface p-4 lg:flex lg:w-72`}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="min-w-0">
            <h1 className="text-base font-medium text-foreground">长期 Bot</h1>
            <p className="text-xs text-secondary">跨设备同步对话与记忆</p>
          </div>
          <div className="flex items-center gap-1">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="刷新 Bot 列表"
              onClick={() => void store.refreshAll()}
              disabled={state.listLoading || !state.connected}
            >
              <RefreshCw className={`h-4 w-4 ${state.listLoading ? 'animate-spin' : ''}`} />
            </Button>
            <Button
              type="button"
              size="sm"
              onClick={() => {
                setCreating(true)
                setEditingBotId(null)
                setMobileListOpen(false)
                store.resetCreateError()
              }}
              disabled={!state.connected}
            >
              <Plus className="h-4 w-4" />
              新建
            </Button>
          </div>
        </div>

        {!state.connected ? (
          <Alert tone="warning" title="当前离线">
            连上设备后自动读取这组设备的共享 Bot。
          </Alert>
        ) : null}

        {state.listError ? (
          <Alert tone="danger" title={state.bots.length > 0 ? '刷新列表失败' : '加载失败'}>
            <div className="flex flex-col gap-2">
              <span>{state.listError}</span>
              <Button type="button" variant="secondary" size="sm" onClick={() => void store.refreshBots()}>
                重试
              </Button>
            </div>
          </Alert>
        ) : null}

        <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto">
          {state.listLoading && state.bots.length === 0 ? (
            <div className="flex flex-col gap-2 py-2">
              <Skeleton label="正在读取 Bot 列表" lines={2} />
              <Skeleton label="正在读取 Bot 列表" lines={2} />
            </div>
          ) : state.bots.length === 0 ? (
            <EmptyState
              icon={<Bot className="h-5 w-5" />}
              title="还没有 Bot"
              description="创建一个长期 Bot 持续讨论项目，或直接去工单中心派发任务。"
              action={
                <div className="flex flex-wrap justify-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    onClick={() => {
                      setCreating(true)
                      setMobileListOpen(false)
                    }}
                  >
                    <Plus className="h-4 w-4" />
                    新建 Bot
                  </Button>
                  <Link to="/tickets">
                    <Button type="button" variant="secondary" size="sm">
                      <ListChecks className="h-4 w-4" />
                      工单中心
                    </Button>
                  </Link>
                </div>
              }
            />
          ) : (
            state.bots.map((bot) => {
              const selected = !creating && state.selectedBotId === bot.bot_id
              const botThread = state.threads[bot.bot_id]?.thread
              const hasPending = Boolean(botThread?.pending)
              const hasDraft = Boolean(state.composers[bot.bot_id]?.text.trim())
              return (
                <button
                  key={bot.bot_id}
                  type="button"
                  onClick={() => {
                    setCreating(false)
                    setEditingBotId(null)
                    setMobileListOpen(false)
                    void store.selectBot(bot.bot_id)
                  }}
                  className={`flex w-full min-w-0 flex-col gap-1 rounded-control border px-3 py-2.5 text-left transition-colors ${
                    selected
                      ? 'border-strong bg-surface-muted text-foreground'
                      : 'border-transparent bg-transparent text-foreground hover:bg-surface-muted'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="min-w-0 truncate text-sm font-medium">{bot.name}</span>
                    <span className="shrink-0 text-xs tabular-nums text-secondary">
                      {formatTime(bot.updated_at_ms)}
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5 text-xs text-secondary">
                    <span className="truncate">{bot.project || bot.agent}</span>
                    {hasPending ? (
                      <Badge tone="info" size="sm">
                        等待回复
                      </Badge>
                    ) : null}
                    {hasDraft ? (
                      <Badge tone="neutral" size="sm">
                        草稿
                      </Badge>
                    ) : null}
                  </div>
                </button>
              )
            })
          )}
        </div>

        <div className="border-t border-subtle pt-3">
          <Link
            to="/chat"
            className="flex items-center justify-between gap-2 rounded-control px-2.5 py-2 text-xs text-secondary transition-colors hover:bg-surface-muted hover:text-foreground"
          >
            <span className="inline-flex items-center gap-2">
              <KeyRound className="h-3.5 w-3.5 shrink-0" />
              本地助手（仅本机）
            </span>
            <Badge tone="neutral" size="sm">
              不同步
            </Badge>
          </Link>
        </div>
      </section>

      {/* Right conversation / create / edit surface */}
      <section
        aria-label="Bot 对话区"
        className={`${
          mobileListOpen ? 'hidden lg:flex' : 'flex'
        } min-h-0 min-w-0 flex-1 flex-col gap-4 overflow-hidden`}
      >
        {creating ? (
          <div className="min-h-0 flex-1 overflow-y-auto">
            <BotForm
              key={`${state.networkId ?? 'offline'}:create`}
              mode="create"
              nodes={state.nodes}
              nodesLoading={state.nodesLoading}
              nodesError={state.nodesError}
              pendingRequest={state.createState.pendingRequest}
              busy={state.createState.busy}
              error={state.createState.error}
              uncertain={state.createState.uncertain}
              reconciled={state.createState.reconciled}
              reconciling={state.createState.reconciling}
              onSubmit={handleCreateBot}
              onCancel={() => {
                setCreating(false)
                if (!selectedBot) setMobileListOpen(true)
              }}
              onRefresh={() => void store.reconcileCreate()}
              onRefreshNodes={() => void store.refreshNodes()}
              onDismissError={() => store.resetCreateError()}
            />
          </div>
        ) : !activeBot ? (
          <div className="flex flex-1 items-center justify-center rounded-panel border border-border bg-surface p-6">
            <EmptyState
              icon={<MessageSquare className="h-5 w-5" />}
              title="选择一个 Bot 开始对话"
              description="也可以新建长期 Bot，或前往工单中心直接派发独立工单。"
              action={
                <div className="flex flex-wrap justify-center gap-2">
                  <Button type="button" onClick={() => setCreating(true)}>
                    <Plus className="h-4 w-4" />
                    新建 Bot
                  </Button>
                  <Link to="/tickets">
                    <Button type="button" variant="secondary">
                      <ListChecks className="h-4 w-4" />
                      工单中心
                    </Button>
                  </Link>
                </div>
              }
            />
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col rounded-panel border border-border bg-surface">
            {/* Bot Header */}
            <header className="flex flex-wrap items-center justify-between gap-3 border-b border-border px-4 py-3">
              <div className="flex min-w-0 flex-1 items-center gap-2">
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  className="lg:hidden"
                  aria-label="返回 Bot 列表"
                  onClick={() => setMobileListOpen(true)}
                >
                  <ArrowLeft className="h-4 w-4" />
                </Button>
                <div className="min-w-0">
                  <div className="flex flex-wrap items-center gap-2">
                    <h2 className="truncate text-base font-medium text-foreground">{activeBot.name}</h2>
                    <Badge tone="neutral" size="sm">
                      {activeBot.agent}
                      {activeBot.model ? ` · ${activeBot.model}` : ''}
                    </Badge>
                    {threadState?.replicaLagging ? (
                      <Badge tone="warning" size="sm">
                        同步中
                      </Badge>
                    ) : null}
                  </div>
                  <p className="mt-0.5 truncate text-xs text-secondary">
                    {[
                      activeBot.project ? `项目：${activeBot.project}` : null,
                      resolvedDefaultNode && resolvedDefaultNode.kind !== 'unset'
                        ? `默认节点：${resolvedDefaultNode.label}`
                        : null,
                      activeBot.cwd ? `目录：${activeBot.cwd}` : null,
                    ]
                      .filter(Boolean)
                      .join(' · ') || '共享历史与记忆会在你的设备间同步'}
                  </p>
                </div>
              </div>

              <div className="flex items-center gap-2">
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    void store.refreshThread(activeBot.bot_id)
                    void store.refreshNodes()
                  }}
                  disabled={Boolean(threadState?.loading || threadState?.refreshing)}
                >
                  <RefreshCw className={`h-4 w-4 ${threadState?.refreshing ? 'animate-spin' : ''}`} />
                  刷新
                </Button>
                <Button
                  type="button"
                  variant={editingBotId === activeBot.bot_id ? 'primary' : 'secondary'}
                  size="sm"
                  onClick={() => {
                    store.resetUpdateError(activeBot.bot_id)
                    setEditingBotId((current) => (current === activeBot.bot_id ? null : activeBot.bot_id))
                  }}
                >
                  <SlidersHorizontal className="h-4 w-4" />
                  设置与记忆
                </Button>
              </div>
            </header>

            {/* Collapsible Bot profile & memory editor */}
            {editingBotId === activeBot.bot_id ? (
              <div className="max-h-[60%] overflow-y-auto border-b border-border bg-background p-4">
                <BotForm
                  key={`${state.networkId ?? 'offline'}:${activeBot.bot_id}`}
                  mode="edit"
                  bot={activeBot}
                  nodes={state.nodes}
                  nodesLoading={state.nodesLoading}
                  nodesError={state.nodesError}
                  pendingRequest={updateState?.pendingRequest}
                  busy={Boolean(updateState?.busy)}
                  error={updateState?.error ?? null}
                  uncertain={Boolean(updateState?.uncertain)}
                  reconciled={Boolean(updateState?.reconciled)}
                  reconciling={Boolean(updateState?.reconciling)}
                  onSubmit={handleUpdateBot}
                  onCancel={() => setEditingBotId(null)}
                  onRefresh={() => void store.reconcileUpdate(activeBot.bot_id)}
                  onRefreshNodes={() => void store.refreshNodes()}
                  onDismissError={() => store.resetUpdateError(activeBot.bot_id)}
                />
              </div>
            ) : null}

            {/* Thread timeline with preserved scroll & jump-to-latest affordance */}
            <div className="relative flex min-h-0 flex-1 flex-col">
              <div
                ref={timelineRef}
                onScroll={handleTimelineScroll}
                className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto p-4"
              >
                {threadState?.error && thread ? (
                  <Alert tone="danger" title="刷新对话失败">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span>{threadState.error}</span>
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        onClick={() => void store.refreshThread(activeBot.bot_id)}
                      >
                        重试刷新
                      </Button>
                    </div>
                  </Alert>
                ) : null}

                {thread?.next_before ? (
                  <div className="flex flex-col items-center gap-2">
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => void handleLoadOlderMessages()}
                      disabled={Boolean(threadState?.loadingOlder)}
                    >
                      <ChevronUp className="h-4 w-4" />
                      {threadState?.loadingOlder ? '加载更早消息中…' : '加载更早消息'}
                    </Button>
                    {threadState?.olderError ? (
                      <Alert tone="danger" title={threadState.olderError} />
                    ) : null}
                  </div>
                ) : null}

                {threadState?.loading && !thread ? (
                  <div className="flex flex-col gap-3 py-4">
                    <Skeleton label="正在读取对话" lines={3} />
                    <Skeleton label="正在读取对话" lines={2} />
                  </div>
                ) : threadState?.error && !thread ? (
                  <Alert tone="danger" title="读取对话失败">
                    <div className="flex flex-col gap-2">
                      <span>{threadState.error}</span>
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        onClick={() => void store.refreshThread(activeBot.bot_id)}
                      >
                        重试
                      </Button>
                    </div>
                  </Alert>
                ) : !thread || thread.messages.length === 0 ? (
                  <EmptyState
                    icon={<MessageSquare className="h-5 w-5" />}
                    title={`开始与 ${activeBot.name} 对话`}
                    description="正常发送消息进行讨论；如需直接整理待确认工单而不调用模型，可切换下方「生成工单草稿」。"
                  />
                ) : (
                  thread.messages.map((message) => {
                    const isUser = message.role === 'user'
                    const isError = message.role === 'error'
                    return (
                      <article
                        key={message.message_id}
                        className={`flex flex-col gap-2 ${isUser ? 'items-end' : 'items-start'}`}
                      >
                        <div
                          className={`max-w-[90%] min-w-0 rounded-panel border px-4 py-3 lg:max-w-[78%] ${
                            isUser
                              ? 'border-strong bg-surface-muted text-foreground'
                              : isError
                                ? 'border-danger bg-surface text-danger'
                                : 'border-border bg-background text-foreground'
                          }`}
                        >
                          <div className="mb-1 flex items-center justify-between gap-3 text-xs text-secondary">
                            <span className="font-medium">
                              {isUser ? '你' : isError ? '回复异常' : activeBot.name}
                            </span>
                            <span className="tabular-nums">{formatTime(message.created_at_ms)}</span>
                          </div>
                          <p className="whitespace-pre-wrap break-words text-sm leading-relaxed">
                            {message.content}
                          </p>
                        </div>

                        {message.proposals.length > 0 ? (
                          <div className="flex w-full max-w-[96%] flex-col gap-2 lg:max-w-[85%]">
                            {message.proposals.map((proposal) => {
                              const key = `${activeBot.bot_id}:${proposal.proposal_id}`
                              const decisionState =
                                state.proposalDecisions[key] ?? emptyProposalDecisionState()
                              return (
                                <ProposalCard
                                  key={`${state.networkId ?? 'offline'}:${activeBot.bot_id}:${proposal.proposal_id}`}
                                  proposal={proposal}
                                  botDefaultNode={activeBot.target_node}
                                  nodes={state.nodes}
                                  nodesLoading={state.nodesLoading}
                                  nodesError={state.nodesError}
                                  decisionState={decisionState}
                                  rpc={ready ? rpc : null}
                                  onDispatch={async (draft: TicketDraft) => {
                                    await store.decideProposal(
                                      activeBot.bot_id,
                                      proposal.proposal_id,
                                      'dispatch',
                                      draft,
                                    )
                                  }}
                                  onDismiss={async () => {
                                    await store.decideProposal(
                                      activeBot.bot_id,
                                      proposal.proposal_id,
                                      'dismiss',
                                    )
                                  }}
                                  onRefresh={() => void store.refreshThread(activeBot.bot_id)}
                                  onReconcile={() =>
                                    void store.reconcileProposal(activeBot.bot_id, proposal.proposal_id)
                                  }
                                  onRefreshNodes={() => void store.refreshNodes()}
                                  onClearError={() =>
                                    store.clearProposalError(activeBot.bot_id, proposal.proposal_id)
                                  }
                                />
                              )
                            })}
                          </div>
                        ) : null}
                      </article>
                    )
                  })
                )}

                {thread?.pending ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2 text-sm text-secondary">
                    <span className="inline-flex items-center gap-2">
                      <Loader2 className="h-4 w-4 animate-spin" />
                      等待 Bot 回复…
                    </span>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => void store.refreshThread(activeBot.bot_id)}
                    >
                      刷新
                    </Button>
                  </div>
                ) : null}
              </div>

              {!isNearBottom && thread && thread.messages.length > 0 ? (
                <div className="pointer-events-none absolute inset-x-0 bottom-3 flex justify-end px-4">
                  <Button
                    type="button"
                    variant="secondary"
                    size="sm"
                    className="pointer-events-auto shadow-sm"
                    onClick={() => scrollToLatest('smooth')}
                  >
                    <ChevronDown className="h-4 w-4" />
                    {hasUnreadBelow ? '有新消息 · 跳到最新' : '跳到最新'}
                  </Button>
                </div>
              ) : null}
            </div>

            {/* Composer */}
            <form
              className="flex flex-col gap-3 border-t border-border bg-surface p-4"
              onSubmit={(e) => void handleSend(e)}
            >
              {composer.error ? (
                <Alert
                  tone="danger"
                  title={composer.uncertain ? '发送结果尚未确认' : '发送未完成'}
                  onDismiss={composer.uncertain ? undefined : () => store.clearSendError(activeBot.bot_id)}
                >
                  <div className="flex flex-col gap-2">
                    <span>{composer.error}</span>
                    {composer.uncertain ? (
                      <div className="flex flex-wrap gap-2">
                        <Button
                          type="button"
                          variant="secondary"
                          size="sm"
                          onClick={() => void store.reconcileSend(activeBot.bot_id)}
                          disabled={composer.reconciling || composer.sending}
                        >
                          <RefreshCw className={`h-3.5 w-3.5 ${composer.reconciling ? 'animate-spin' : ''}`} />
                          {composer.reconciling ? '正在检查…' : '检查发送状态'}
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          onClick={() => void submitComposerSend()}
                          disabled={!canSendNow}
                        >
                          重试发送
                        </Button>
                      </div>
                    ) : null}
                  </div>
                </Alert>
              ) : null}

              <div className="flex flex-wrap items-center justify-between gap-2">
                <SegmentedControl
                  label="发送方式"
                  options={INTENT_OPTIONS}
                  value={composer.intent}
                  onValueChange={(value) => {
                    if (!composerLocked) {
                      store.setDraftIntent(activeBot.bot_id, value as BotSendIntent)
                    }
                  }}
                />
                <span className="text-xs text-secondary">
                  {composer.uncertain
                    ? composer.reconciled
                      ? '暂时没看到这条消息，可以重试发送'
                      : '内容已保留，请先刷新状态。'
                    : composer.intent === 'ticket'
                      ? '不调用模型，直接整理为待确认工单草稿'
                      : 'Enter 发送，Shift+Enter 换行'}
                </span>
              </div>

              <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
                <div className="min-w-0 flex-1">
                  <Textarea
                    label={composer.intent === 'ticket' ? '描述要整理的任务' : `发给 ${activeBot.name}`}
                    value={composer.text}
                    onChange={(e) => store.setDraftText(activeBot.bot_id, e.target.value)}
                    onKeyDown={handleKeyDown}
                    rows={3}
                    placeholder={
                      composer.intent === 'ticket'
                        ? '输入任务内容，系统将生成可编辑的待确认工单草稿…'
                        : '讨论问题，或说明需要在哪台电脑执行什么工作…'
                    }
                    disabled={composerLocked}
                  />
                </div>
                <Button type="submit" disabled={!canSendNow}>
                  {composer.intent === 'ticket' ? (
                    <FilePlus2 className="h-4 w-4" />
                  ) : (
                    <Send className="h-4 w-4" />
                  )}
                  {composer.sending
                    ? '发送中…'
                    : composer.uncertain
                      ? '重试'
                      : composer.intent === 'ticket'
                        ? '生成草稿'
                        : '发送'}
                </Button>
              </div>
            </form>
          </div>
        )}
      </section>
    </div>
  )
}
