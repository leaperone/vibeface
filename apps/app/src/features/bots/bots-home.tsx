import { Link } from '@tanstack/react-router'
import {
  draftNeedsConfirmation,
  nodeCanReply,
  phoneReplies,
} from '@vibeface/client/bot-history.ts'
import { planCommand, planStepPrefix, prerequisiteHint, resolveWork, workCopy } from '@vibeface/client/bot-work.ts'
import {
  resolveTargetNode,
  type BotSendIntent,
  type BotWork,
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
import { directApiHost } from './direct-api'
import { DirectApiDialog, type BotReplyMode } from './direct-api-dialog'
import { useDirectBots } from './direct-bots-context'
import { ProposalCard } from './proposal-card'

const INTENT_OPTIONS = [
  { value: 'chat', label: '对话讨论' },
  { value: 'ticket', label: '生成工单草稿' },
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
  const { ready, link, retryNow } = useDevice()
  const { state, store } = useBots()
  const directBots = useDirectBots()
  const [creating, setCreating] = useState(false)
  const [editingBotId, setEditingBotId] = useState<string | null>(null)
  const [apiDialogOpen, setApiDialogOpen] = useState(false)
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
  const editedProposals = useRef(new Set<string>())
  const [isNearBottom, setIsNearBottom] = useState(true)
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false)

  const activeScopeKey = directBots?.scopeKey ?? state.networkId ?? 'offline'

  // Clear local panel state on network switch so prior network forms never linger.
  useEffect(() => {
    setCreating(false)
    setEditingBotId(null)
    setApiDialogOpen(false)
    positionedScopeRef.current = null
    prependAnchorRef.current = null
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [activeScopeKey])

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

  const bots = directBots?.history.list(state.bots) ?? state.bots

  // Keep the same conversation selected while the transport is reconnecting.
  const lastSelected = useRef<{ scope: string; id: string } | null>(null)
  useEffect(() => {
    if (state.selectedBotId) {
      lastSelected.current = { scope: activeScopeKey, id: state.selectedBotId }
    } else if (!creating && bots.length) {
      const last = lastSelected.current
      const selected = last?.scope === activeScopeKey && bots.some(b => b.bot_id === last.id) ? last.id : bots[0].bot_id
      void store.selectBot(selected)
    }
  }, [activeScopeKey, creating, state.selectedBotId, bots, store])

  const selectedBot = bots.find((b) => b.bot_id === state.selectedBotId) ?? null
  const threadState = selectedBot ? (state.threads[selectedBot.bot_id] ?? emptyThreadState()) : null
  const thread =
    threadState?.thread && selectedBot && threadState.thread.bot.bot_id === selectedBot.bot_id
      ? threadState.thread
      : null
  const local = selectedBot ? directBots?.history.view(selectedBot.bot_id, thread) : undefined
  const activeBot = thread?.bot ?? selectedBot ?? local?.bot ?? null
  const nodeComposer = selectedBot
    ? (state.composers[selectedBot.bot_id] ?? emptyComposerState())
    : emptyComposerState()
  const canUseNode = nodeCanReply(state.connected, state.nodes, activeBot?.agent)
  const sharedDraft = local && nodeComposer.intent === 'chat' &&
    !nodeComposer.uncertain && !nodeComposer.sending && !nodeComposer.reconciling
  const direct = Boolean(
    phoneReplies(local, canUseNode) &&
      nodeComposer.intent === 'chat' &&
      !nodeComposer.uncertain &&
      !nodeComposer.sending &&
      !nodeComposer.reconciling,
  )
  const composer =
    sharedDraft && local
      ? {
          ...emptyComposerState(),
          text: local.busy ? '' : local.draft,
          sending: local.busy,
          error: local.error ?? nodeComposer.error ?? null,
        }
      : nodeComposer
  const currentTarget =
    direct && local?.model
      ? {
          kind: 'phone' as const,
          apiBaseUrl: local.model.apiBaseUrl,
          apiModel: local.model.apiModel,
        }
      : { kind: 'node' as const }
  const needsDraftConfirm = Boolean(sharedDraft && draftNeedsConfirmation(local, canUseNode))
  const keyReady = Boolean(local?.model && directBots?.hasKeyFor(local.model))
  const replyMode: BotReplyMode = local?.model ? (local.mode === 'phone' ? 'phone' : 'auto') : 'node'
  const replySwitchLocked = Boolean(
    local?.unsaved ||
      local?.busy ||
      nodeComposer.uncertain ||
      nodeComposer.sending ||
      nodeComposer.reconciling ||
      nodeComposer.intent === 'ticket',
  )
  const updateState = selectedBot ? state.updateStateByBot[selectedBot.bot_id] : undefined

  const threadScopeKey = activeBot ? `${activeScopeKey}:${activeBot.bot_id}` : null
  const messages = local?.messages ?? thread?.messages ?? []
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
    if (!el || !threadScopeKey || (!thread && messages.length === 0)) return

    const pendingMarker = thread?.pending ?? (local?.busy ? 'direct-busy' : null)

    if (positionedScopeRef.current !== threadScopeKey) {
      el.scrollTop = el.scrollHeight
      positionedScopeRef.current = threadScopeKey
      nearBottomRef.current = true
      setIsNearBottom(true)
      setHasUnreadBelow(false)
      lastHeadIdRef.current = firstMsgId
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = pendingMarker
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
      Boolean(pendingMarker && pendingMarker !== lastPendingRef.current)
    if (tailAdvanced) {
      if (nearBottomRef.current) {
        el.scrollTop = el.scrollHeight
        setHasUnreadBelow(false)
      } else {
        setHasUnreadBelow(true)
      }
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = pendingMarker
    }
  }, [threadScopeKey, thread, firstMsgId, lastMsgId, messages.length, thread?.pending, local?.busy])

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

  function handleDraftChange(text: string) {
    if (!activeBot) return
    if (sharedDraft && directBots) {
      if (nodeComposer.error) store.clearSendError(activeBot.bot_id)
      directBots.history.draft(activeBot.bot_id, text, currentTarget)
    } else {
      if (nodeComposer.intent === 'ticket') directBots?.history.saveTicketDraft(activeBot.bot_id, text)
      store.setDraftText(activeBot.bot_id, text)
    }
  }

  async function submitComposerSend(work?: BotWork) {
    if (!activeBot || !canSendNow || sendInFlightRef.current) return
    const id = activeBot.bot_id
    sendInFlightRef.current = true
    try {
      if (direct && !work) {
        if (await directBots?.history.send(activeBot, thread, directBots.askDirect)) scrollToLatest('smooth')
        return
      }
      if (local?.pending) return
      if (sharedDraft && directBots) {
        if (!directBots.history.clearDraft(id)) return
        store.setDraftText(id, composer.text)
      }
      if (nodeComposer.intent === 'ticket' && directBots && !nodeComposer.uncertain &&
          !directBots.history.saveTicketDraft(id, '')) return
      const sent = await store.sendMessage(id, work)
      const after = store.getState()
      const result = after.composers[id]
      if (!sent && after.networkId === state.networkId && !result?.uncertain && result?.text === composer.text) {
        if (sharedDraft) directBots?.history.draft(id, composer.text, { kind: 'node' })
        else if (nodeComposer.intent === 'ticket') directBots?.history.saveTicketDraft(id, composer.text)
      }
      if (sent) {
        if (nodeComposer.intent === 'ticket' && !nodeComposer.keepDraft) store.setDraftIntent(id, 'chat')
        scrollToLatest('smooth')
      }
    } finally {
      sendInFlightRef.current = false
    }
  }

  function proposalLocked(id: string) {
    const key = `${activeBot?.bot_id}:${id}`
    const decision = store.getState().proposalDecisions[key]
    return Boolean(editedProposals.current.has(key) || decision?.busy || decision?.uncertain || decision?.reconciling)
  }

  async function handleRunPlan(command: string) {
    if (!activeBot || !canRunPlan || sendInFlightRef.current) return
    const resolved = resolveWork(command, thread, proposalLocked)
    if (!resolved) return
    if ('problem' in resolved) {
      window.alert(resolved.problem)
      return
    }
    sendInFlightRef.current = true
    try {
      if (await store.sendMessage(activeBot.bot_id, resolved.action, command)) scrollToLatest('smooth')
    } finally {
      sendInFlightRef.current = false
    }
  }

  async function handleComposerSubmit() {
    if (!activeBot || !canSendNow || sendInFlightRef.current) return
    if (!composer.uncertain && composer.intent !== 'ticket') {
      const resolved = resolveWork(composer.text, state.connected ? thread : null, proposalLocked)
      if (resolved) {
        if ('problem' in resolved) {
          window.alert(resolved.problem)
          return
        }
        if (local?.pending) {
          window.alert(workCopy.syncFirst)
          return
        }
        if (direct || local?.draftTarget?.kind === 'phone') {
          if (!window.confirm(`${workCopy.handoffTitle}\n${workCopy.handoffBody}`)) return
        }
        await submitComposerSend(resolved.action)
        return
      }
    }
    await submitComposerSend()
  }

  async function handleSend(event: React.FormEvent) {
    event.preventDefault()
    await handleComposerSubmit()
  }

  function handleKeyDown(event: React.KeyboardEvent<HTMLTextAreaElement>) {
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault()
      void handleComposerSubmit()
    }
  }

  const resolvedDefaultNode = activeBot ? resolveTargetNode(activeBot.target_node, state.nodes) : null
  const waitingForOwner = !directBots && typeof navigator !== 'undefined' && Boolean(navigator.locks)
  const composerLocked =
    waitingForOwner || Boolean(local?.unsaved) || composer.sending || composer.uncertain || composer.reconciling
  const canSendNow =
    !waitingForOwner && !local?.unsaved &&
    !needsDraftConfirm &&
    !composer.sending &&
    !composer.reconciling &&
    (direct
      ? Boolean(activeBot && directBots && keyReady && composer.text.trim())
      : state.connected &&
        !local?.pending &&
        (composer.uncertain ? composer.reconciled : Boolean(composer.text.trim())))
  const canRunPlan = state.connected && !composerLocked && !local?.pending && !thread?.pending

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

        {waitingForOwner ? (
          <Alert tone="info" title="对话正在其他标签页中使用">
            请在原标签页继续聊天，关闭它后这里会自动接手。
          </Alert>
        ) : !state.connected ? (
          <Alert tone="warning" title="当前离线">
            <div className="flex flex-col gap-2">
              <span>已显示缓存的 Bot。可为单个 Bot 授权直连 API 继续对话，重连后自动同步。</span>
              {link.kind === 'offline' ? (
                <div>
                  <Button type="button" variant="secondary" size="sm" onClick={retryNow}>
                    立即重试
                  </Button>
                </div>
              ) : null}
            </div>
          </Alert>
        ) : null}

        {state.listError ? (
          <Alert tone="danger" title={bots.length > 0 ? '刷新列表失败' : '加载失败'}>
            <div className="flex flex-col gap-2">
              <span>{state.listError}</span>
              <Button type="button" variant="secondary" size="sm" onClick={() => void store.refreshBots()}>
                重试
              </Button>
            </div>
          </Alert>
        ) : null}

        <div className="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto">
          {state.listLoading && bots.length === 0 ? (
            <div className="flex flex-col gap-2 py-2">
              <Skeleton label="正在读取 Bot 列表" lines={2} />
              <Skeleton label="正在读取 Bot 列表" lines={2} />
            </div>
          ) : bots.length === 0 ? (
            <EmptyState
              icon={<Bot className="h-5 w-5" />}
              title="还没有 Bot"
              description="创建一个长期 Bot 持续讨论项目，或直接去工单中心派发任务。"
              action={
                <div className="flex flex-wrap justify-center gap-2">
                  <Button
                    type="button"
                    size="sm"
                    disabled={!state.connected}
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
            bots.map((bot) => {
              const selected = !creating && state.selectedBotId === bot.bot_id
              const botThread = state.threads[bot.bot_id]?.thread
              const botLocal = directBots?.history.view(bot.bot_id, botThread)
              const hasPending = Boolean(botThread?.pending || botLocal?.busy)
              const hasDraft = Boolean(
                botLocal?.draft.trim() || botLocal?.ticketDraft.trim() ||
                  (!botLocal || state.composers[bot.bot_id]?.intent === 'ticket') && state.composers[bot.bot_id]?.text.trim(),
              )
              const usesDirect = phoneReplies(botLocal, nodeCanReply(state.connected, state.nodes, bot.agent))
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
                    {usesDirect ? (
                      <Badge tone="info" size="sm">
                        直连 API
                      </Badge>
                    ) : null}
                    {botLocal?.pending ? (
                      <Badge tone="warning" size="sm">
                        待同步 {botLocal.pending}
                      </Badge>
                    ) : null}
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
                    {direct && local?.model ? (
                      <Badge tone="info" size="sm">
                        直连 · {local.model.apiModel}
                      </Badge>
                    ) : local?.mode === 'auto' && local.model ? (
                      <Badge tone="neutral" size="sm">
                        离线自动直连
                      </Badge>
                    ) : null}
                    {direct && !keyReady ? (
                      <Badge tone="warning" size="sm">
                        需填 Key
                      </Badge>
                    ) : null}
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
                {directBots ? (
                  <Button
                    type="button"
                    variant={direct ? 'secondary' : 'ghost'}
                    size="sm"
                    onClick={() => setApiDialogOpen(true)}
                  >
                    <KeyRound className="h-4 w-4" />
                    回复方式
                  </Button>
                ) : null}
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={() => {
                    void store.refreshThread(activeBot.bot_id)
                    void store.refreshNodes()
                  }}
                  disabled={!state.connected || Boolean(threadState?.loading || threadState?.refreshing)}
                >
                  <RefreshCw className={`h-4 w-4 ${threadState?.refreshing ? 'animate-spin' : ''}`} />
                  刷新
                </Button>
                <Button
                  type="button"
                  variant={editingBotId === activeBot.bot_id ? 'primary' : 'secondary'}
                  size="sm"
                  disabled={!state.connected}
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

                {threadState?.loading && !thread && messages.length === 0 ? (
                  <div className="flex flex-col gap-3 py-4">
                    <Skeleton label="正在读取对话" lines={3} />
                    <Skeleton label="正在读取对话" lines={2} />
                  </div>
                ) : threadState?.error && !thread && messages.length === 0 && !direct ? (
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
                ) : messages.length === 0 ? (
                  <EmptyState
                    icon={<MessageSquare className="h-5 w-5" />}
                    title={`开始与 ${activeBot.name} 对话`}
                    description={
                      state.connected || direct
                        ? '正常发送消息进行讨论；如需让模型结合对话起草待确认工单，可切换下方「生成工单草稿」。'
                        : '当前离线。可点上方「回复方式」授权本地 HTTPS API Key 继续聊天，重连后自动同步。'
                    }
                  />
                ) : (
                  messages.map((message) => {
                    const isUser = message.role === 'user'
                    const isError = message.role === 'error'
                    const runPlan = planCommand(thread, message.proposals)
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
                            {message.proposals.some((p) => p.state === 'pending') ? (
                              <p className="text-xs text-secondary">
                                {message.proposals.length > 1 ? workCopy.planHint : workCopy.draftHint}
                              </p>
                            ) : null}
                            {message.proposals.map((proposal, index) => {
                              const key = `${activeBot.bot_id}:${proposal.proposal_id}`
                              const decisionState =
                                state.proposalDecisions[key] ?? emptyProposalDecisionState()
                              return (
                                <ProposalCard
                                  key={`${state.networkId ?? 'offline'}:${activeBot.bot_id}:${proposal.proposal_id}`}
                                  proposal={proposal}
                                  prerequisite={prerequisiteHint(proposal, message.proposals)}
                                  stepPrefix={planStepPrefix(index, message.proposals.length)}
                                  edits={editedProposals.current}
                                  editKey={key}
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
                            {runPlan ? (
                              <div>
                                <Button type="button" size="sm" disabled={!canRunPlan} onClick={() => void handleRunPlan(runPlan)}>
                                  {runPlan}
                                </Button>
                              </div>
                            ) : null}
                          </div>
                        ) : null}
                      </article>
                    )
                  })
                )}

                {local?.busy ? (
                  <div className="flex items-center gap-2 rounded-control border border-border bg-surface-muted px-3 py-2 text-sm text-secondary">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    正在通过直连 API 回复…
                  </div>
                ) : null}

                {thread?.pending ? (
                  <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2 text-sm text-secondary">
                    <span className="inline-flex items-center gap-2">
                      <Loader2 className="h-4 w-4 animate-spin" />
                      {state.connected ? '等待 Bot 回复…' : '等待重新连接…'}
                    </span>
                    <Button
                      type="button"
                      variant="ghost"
                      size="sm"
                      disabled={!state.connected}
                      onClick={() => void store.refreshThread(activeBot.bot_id)}
                    >
                      刷新
                    </Button>
                  </div>
                ) : null}
              </div>

              {!isNearBottom && messages.length > 0 ? (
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
              {local?.pending ? (
                <div className="flex flex-wrap items-center justify-between gap-2 rounded-control border border-border bg-surface-muted px-3 py-2 text-xs text-secondary">
                  <span>
                    {local.syncError ??
                      (local.syncing
                        ? '正在同步直连问答到节点…'
                        : '直连问答已存本机，连上节点后自动同步')}{' '}
                    · {local.pending} 组问答
                  </span>
                  {local.syncError && directBots?.link ? (
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => void directBots.history.sync(activeBot.bot_id, directBots.link!)}
                    >
                      重试同步
                    </Button>
                  ) : null}
                </div>
              ) : null}

              {local?.unsaved ? (
                <Alert tone="danger" title="回复尚未保存">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span>浏览器存储空间不足，请释放空间后重试保存。</span>
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => directBots?.history.saveReply(activeBot.bot_id)}
                    >
                      重试保存
                    </Button>
                  </div>
                </Alert>
              ) : null}

              {needsDraftConfirm ? (
                <Alert tone="warning" title="发送对象已变化">
                  <div className="flex flex-col gap-2">
                    <span>
                      {currentTarget.kind === 'phone'
                        ? `当前草稿原计划发往其他目标。确认后将改发给 ${directApiHost(currentTarget.apiBaseUrl)}（${currentTarget.apiModel}），或先清空草稿。`
                        : '当前草稿原计划发往直连 API。确认后将改发给节点，或先清空草稿。'}
                    </span>
                    <div className="flex flex-wrap gap-2">
                      <Button
                        type="button"
                        size="sm"
                        onClick={() =>
                          directBots?.history.confirmDraftTarget(activeBot.bot_id, currentTarget)
                        }
                      >
                        确认改发到当前目标
                      </Button>
                      <Button
                        type="button"
                        variant="secondary"
                        size="sm"
                        onClick={() => directBots?.history.clearDraft(activeBot.bot_id)}
                      >
                        清空草稿
                      </Button>
                    </div>
                  </div>
                </Alert>
              ) : null}

              {direct && !keyReady && local?.model ? (
                <Alert tone="info" title="请填写本次页面会话的 API Key">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span>
                      当前直连目标为 {directApiHost(local.model.apiBaseUrl)}（{local.model.apiModel}
                      ），API Key 仅保存在当前页面内存，刷新后需重新输入。
                    </span>
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => setApiDialogOpen(true)}
                    >
                      <KeyRound className="h-3.5 w-3.5" />
                      填写 API Key
                    </Button>
                  </div>
                </Alert>
              ) : !state.connected && !direct && directBots ? (
                <Alert tone="info" title="当前离线，可改用直连 API 继续聊天">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span>
                      为 {activeBot.name} 授权本地 HTTPS API Key 后可继续聊天，仅存本页内存，重连后自动同步。
                    </span>
                    <Button
                      type="button"
                      variant="secondary"
                      size="sm"
                      onClick={() => setApiDialogOpen(true)}
                    >
                      <KeyRound className="h-3.5 w-3.5" />
                      配置直连 API
                    </Button>
                  </div>
                </Alert>
              ) : null}

              {composer.error ? (
                <Alert
                  tone="danger"
                  title={composer.uncertain ? '发送结果尚未确认' : '发送未完成'}
                  onDismiss={
                    composer.uncertain || direct
                      ? undefined
                      : () => store.clearSendError(activeBot.bot_id)
                  }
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
                  value={direct ? 'chat' : composer.intent}
                  onValueChange={(value) => {
                    if (composerLocked) return
                    if (value === 'ticket' && (!state.connected || Boolean(local?.pending))) {
                      return
                    }
                    if (value === composer.intent) return
                    const id = activeBot.bot_id
                    if (value === 'chat' && directBots && !directBots.history.saveTicketDraft(id, composer.text)) return
                    store.setDraftIntent(id, value as BotSendIntent)
                    if (local) store.setDraftText(id, value === 'ticket' ? local.ticketDraft : '')
                  }}
                />
                <span className="text-xs text-secondary">
                  {direct
                    ? '直连 API 仅支持聊天，不执行工具或派发工单'
                    : composer.uncertain
                      ? composer.reconciled
                        ? '暂时没看到这条消息，可以重试发送'
                        : '内容已保留，请先刷新状态。'
                      : composer.intent === 'ticket'
                        ? workCopy.ticketDraftHint
                        : 'Enter 发送，Shift+Enter 换行'}
                </span>
              </div>

              <div className="flex flex-col gap-2 sm:flex-row sm:items-end">
                <div className="min-w-0 flex-1">
                  <Textarea
                    label={composer.intent === 'ticket' ? '描述要整理的任务' : `发给 ${activeBot.name}`}
                    value={composer.text}
                    onChange={(e) => handleDraftChange(e.target.value)}
                    onKeyDown={handleKeyDown}
                    rows={3}
                    placeholder={
                      direct
                        ? keyReady
                          ? `通过直连 API 发给 ${activeBot.name}…`
                          : '请先在上方填写本次会话的 API Key…'
                        : !state.connected
                          ? '当前离线，点上方「回复方式」可授权直连 API 继续聊天…'
                          : composer.intent === 'ticket'
                            ? '输入任务内容，模型将生成可编辑的待确认工单草稿…'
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

            {directBots ? (
              <DirectApiDialog
                open={apiDialogOpen}
                onOpenChange={setApiDialogOpen}
                bot={activeBot}
                currentMode={replyMode}
                botModel={local?.model}
                sessionModel={directBots.apiModel}
                hasMatchingKey={keyReady}
                locked={replySwitchLocked}
                onApplyNode={() => directBots.history.choose(activeBot.bot_id, undefined, 'auto')}
                onApplyDirect={(mode, credentials) => {
                  try {
                    const model = credentials.apiKey
                      ? directBots.setApiKey({
                          apiBaseUrl: credentials.apiBaseUrl,
                          apiModel: credentials.apiModel,
                          apiKey: credentials.apiKey,
                        })
                      : {
                          apiBaseUrl: credentials.apiBaseUrl,
                          apiModel: credentials.apiModel,
                        }
                    const saved = directBots.history.choose(activeBot.bot_id, model, mode)
                    if (!saved) {
                      return { ok: false, error: '无法保存回复方式，请检查浏览器存储空间。' }
                    }
                    return { ok: true }
                  } catch (err) {
                    return {
                      ok: false,
                      error: err instanceof Error ? err.message : '请检查 HTTPS 地址、模型和 API Key。',
                    }
                  }
                }}
                onClearSessionKey={() => {
                  directBots.clearApiKey()
                }}
              />
            ) : null}
          </div>
        )}
      </section>
    </div>
  )
}
