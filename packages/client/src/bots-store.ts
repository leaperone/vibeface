// Shared network-scoped state controller for durable Bots, threads, pagination,
// per-bot drafts, per-operation idempotent call_refs, and replica-lag / stale-response guards.

import {
  botErrorMessage,
  botProfileMatchesUpdate,
  createBot,
  createCallRef,
  decideBotProposal,
  getBot,
  isUncertainWriteError,
  listBots,
  sendBotMessage,
  threadHasActiveWork,
  updateBot,
  type BotCreateInput,
  type BotDecideInput,
  type BotMessage,
  type BotProfile,
  type BotProposal,
  type BotProposalDecision,
  type BotSendInput,
  type BotSendIntent,
  type BotThread,
  type BotUpdateInput,
  type TicketDraft,
} from './bots.ts'
import type { ChangedEvent } from './lib/progress.ts'
import { listNodes, type NodeInfo } from './nodes.ts'
import type { RpcCaller } from './tickets.ts'

export interface BotsTransport {
  readonly networkId: string
  readonly nodeId: string
  readonly generation: number
  isCurrent(): boolean
  rpc: RpcCaller
  subscribe(listener: (event: ChangedEvent) => void): () => void
}

export interface BotComposerState {
  text: string
  intent: BotSendIntent
  sending: boolean
  error: string | null
  uncertain: boolean
  reconciled: boolean
  reconciling: boolean
  pendingCallRef: string | null
  acceptingNode: string | null
  pendingRequest: BotSendInput | null
}

export interface ProposalDecisionState {
  busy: boolean
  decision: BotProposalDecision | null
  callRef: string | null
  pendingRequest: BotDecideInput | null
  error: string | null
  uncertain: boolean
  reconciled: boolean
  reconciling: boolean
}

export interface BotThreadState {
  thread: BotThread | null
  loading: boolean
  refreshing: boolean
  loadingOlder: boolean
  error: string | null
  olderError: string | null
  loadedOlder: boolean
  replicaLagging: boolean
}

export interface BotCreateState {
  busy: boolean
  error: string | null
  uncertain: boolean
  reconciled: boolean
  reconciling: boolean
  pendingCallRef: string | null
  pendingRequest: BotCreateInput | null
  reconciledBot: BotProfile | null
}

export interface BotUpdateState {
  busy: boolean
  error: string | null
  uncertain: boolean
  reconciled: boolean
  reconciling: boolean
  pendingCallRef: string | null
  pendingRequest: BotUpdateInput | null
}

export interface BotsState {
  connected: boolean
  networkId: string | null
  bots: BotProfile[]
  nodes: NodeInfo[]
  nodesLoading: boolean
  nodesError: string | null
  listLoading: boolean
  listError: string | null
  selectedBotId: string | null
  threads: Record<string, BotThreadState>
  composers: Record<string, BotComposerState>
  proposalDecisions: Record<string, ProposalDecisionState>
  createState: BotCreateState
  updateStateByBot: Record<string, BotUpdateState>
}

export interface BotsStoreOptions {
  pageSize?: number
  subscribeDebounceMs?: number
  pollIntervalMs?: number
  maxPollTicks?: number
  callRefFactory?: () => string
}

const DEFAULT_PAGE_SIZE = 30
const DEFAULT_SUBSCRIBE_DEBOUNCE_MS = 200
const DEFAULT_POLL_INTERVAL_MS = 2500
const DEFAULT_MAX_POLL_TICKS = 40

export function emptyComposerState(): BotComposerState {
  return {
    text: '',
    intent: 'chat',
    sending: false,
    error: null,
    uncertain: false,
    reconciled: false,
    reconciling: false,
    pendingCallRef: null,
    acceptingNode: null,
    pendingRequest: null,
  }
}

export function emptyThreadState(): BotThreadState {
  return {
    thread: null,
    loading: false,
    refreshing: false,
    loadingOlder: false,
    error: null,
    olderError: null,
    loadedOlder: false,
    replicaLagging: false,
  }
}

export function emptyProposalDecisionState(): ProposalDecisionState {
  return {
    busy: false,
    decision: null,
    callRef: null,
    pendingRequest: null,
    error: null,
    uncertain: false,
    reconciled: false,
    reconciling: false,
  }
}

export function emptyCreateState(): BotCreateState {
  return {
    busy: false,
    error: null,
    uncertain: false,
    reconciled: false,
    reconciling: false,
    pendingCallRef: null,
    pendingRequest: null,
    reconciledBot: null,
  }
}

export function emptyUpdateState(): BotUpdateState {
  return {
    busy: false,
    error: null,
    uncertain: false,
    reconciled: false,
    reconciling: false,
    pendingCallRef: null,
    pendingRequest: null,
  }
}

function cloneTicketDraft(draft: TicketDraft): TicketDraft {
  return {
    title: draft.title,
    prompt: draft.prompt,
    cwd: draft.cwd,
    target_node: draft.target_node ?? null,
    agent: draft.agent,
    model: draft.model ?? null,
  }
}

function decisionKey(botId: string, proposalId: string): string {
  return `${botId}:${proposalId}`
}

function draftScopeKey(networkId: string, botId: string): string {
  return `${networkId}:${botId}`
}

function sortBotsByActivity(bots: readonly BotProfile[]): BotProfile[] {
  return [...bots].sort((a, b) => b.updated_at_ms - a.updated_at_ms || a.bot_id.localeCompare(b.bot_id))
}

function upsertBotProfile(bots: readonly BotProfile[], profile: BotProfile): BotProfile[] {
  const existing = bots.find((item) => item.bot_id === profile.bot_id)
  if (existing) {
    return sortBotsByActivity(bots.map((item) => (item.bot_id === profile.bot_id ? profile : item)))
  }
  return sortBotsByActivity([profile, ...bots])
}

/**
 * Merges a freshly fetched latest thread page into existing state without dropping older
 * paginated messages or downgrading newer write-acknowledged proposals/messages when a
 * local replica lags behind a recent write.
 */
function mergeThreadRead(
  existing: BotThreadState | undefined,
  incoming: BotThread,
  guards: {
    authoritativeMessageIds: Set<string>
    decidedProposals: Map<string, BotProposal>
    writeProfile: BotProfile | null
  },
): { thread: BotThread; loadedOlder: boolean; replicaLagging: boolean } {
  const prevThread = existing?.thread ?? null
  const incomingIds = new Set(incoming.messages.map((m) => m.message_id))

  // Detect replica lag: a message acknowledged by our own bot_send is not yet visible in bot_get.
  let replicaLagging = false
  for (const ackId of guards.authoritativeMessageIds) {
    if (!incomingIds.has(ackId)) {
      replicaLagging = true
      break
    }
  }
  if (!replicaLagging && guards.writeProfile) {
    if (incoming.bot.updated_at_ms < guards.writeProfile.updated_at_ms) {
      replicaLagging = true
    }
  }

  // Merge older paginated messages that precede the newest page.
  let mergedMessages: BotMessage[]
  let nextBefore = incoming.next_before ?? null
  const loadedOlder = Boolean(existing?.loadedOlder)
  if (prevThread && loadedOlder && incoming.messages.length > 0) {
    const firstIncomingId = incoming.messages[0].message_id
    const overlapIndex = prevThread.messages.findIndex((m) => m.message_id === firstIncomingId)
    const olderPrefix =
      overlapIndex > 0
        ? prevThread.messages.slice(0, overlapIndex).filter((m) => !incomingIds.has(m.message_id))
        : prevThread.messages.filter(
            (m) => !incomingIds.has(m.message_id) && m.created_at_ms <= incoming.messages[0].created_at_ms,
          )
    mergedMessages = [...olderPrefix, ...incoming.messages]
    nextBefore = prevThread.next_before ?? null
  } else {
    mergedMessages = [...incoming.messages]
  }

  // If a write-acknowledged message is missing due to replica lag, keep it appended until replica catches up.
  if (replicaLagging && prevThread) {
    const mergedIds = new Set(mergedMessages.map((m) => m.message_id))
    for (const msg of prevThread.messages) {
      if (guards.authoritativeMessageIds.has(msg.message_id) && !mergedIds.has(msg.message_id)) {
        mergedMessages.push(msg)
        mergedIds.add(msg.message_id)
      }
    }
  }

  // Prevent a lagging read from reverting a write-acknowledged non-pending proposal back to pending.
  if (guards.decidedProposals.size > 0) {
    mergedMessages = mergedMessages.map((msg) => {
      if (msg.proposals.length === 0) return msg
      let changed = false
      const proposals = msg.proposals.map((proposal) => {
        const acked = guards.decidedProposals.get(proposal.proposal_id)
        if (!acked) return proposal
        if (proposal.state === 'pending' && acked.state !== 'pending') {
          replicaLagging = true
          changed = true
          return acked
        }
        // Once the server confirms the non-pending state (with equal or richer ticket data), drop the guard.
        if (proposal.state !== 'pending') {
          if (proposal.ticket || !acked.ticket) {
            guards.decidedProposals.delete(proposal.proposal_id)
          } else {
            replicaLagging = true
            changed = true
            return acked
          }
        }
        return proposal
      })
      return changed ? { ...msg, proposals } : msg
    })
  }

  // Once all acknowledged messages appear in incoming, clear them from the lag set.
  for (const ackId of [...guards.authoritativeMessageIds]) {
    if (incomingIds.has(ackId)) {
      guards.authoritativeMessageIds.delete(ackId)
    }
  }

  // Protect bot profile against a lagging read downgrading an acknowledged write revision.
  let bot = incoming.bot
  if (guards.writeProfile) {
    if (incoming.bot.revision === guards.writeProfile.revision || incoming.bot.updated_at_ms > guards.writeProfile.updated_at_ms) {
      guards.writeProfile = null
    } else if (incoming.bot.updated_at_ms < guards.writeProfile.updated_at_ms) {
      bot = guards.writeProfile
    }
  }

  const pending =
    incoming.pending ?? (replicaLagging && prevThread?.pending && guards.authoritativeMessageIds.has(prevThread.pending) ? prevThread.pending : null)

  return {
    thread: {
      bot,
      messages: mergedMessages,
      next_before: nextBefore,
      pending,
    },
    loadedOlder,
    replicaLagging,
  }
}

export interface BotsStore {
  getState(): BotsState
  subscribe(listener: () => void): () => void
  setTransport(transport: BotsTransport | null): void
  dispose(): void
  refreshAll(options?: { background?: boolean }): Promise<void>
  refreshBots(options?: { background?: boolean }): Promise<boolean>
  refreshNodes(): Promise<boolean>
  selectBot(botId: string | null): Promise<void>
  refreshThread(botId: string, options?: { background?: boolean }): Promise<boolean>
  loadOlderMessages(botId: string): Promise<void>
  setDraftText(botId: string, text: string): void
  setDraftIntent(botId: string, intent: BotSendIntent): void
  clearSendError(botId: string): void
  reconcileSend(botId: string): Promise<'applied' | 'not_found' | 'failed'>
  sendMessage(botId: string): Promise<BotThread | null>
  decideProposal(
    botId: string,
    proposalId: string,
    decision: BotProposalDecision,
    draft?: TicketDraft,
  ): Promise<BotThread | null>
  reconcileProposal(botId: string, proposalId: string): Promise<'applied' | 'not_found' | 'failed'>
  clearProposalError(botId: string, proposalId: string): void
  createBot(input: Omit<BotCreateInput, 'call_ref'>): Promise<BotProfile | null>
  reconcileCreate(): Promise<{ outcome: 'applied'; bot: BotProfile } | { outcome: 'not_found' } | { outcome: 'failed' }>
  resetCreateError(): void
  updateBot(input: Omit<BotUpdateInput, 'call_ref'>): Promise<BotProfile | null>
  reconcileUpdate(botId: string): Promise<'applied' | 'conflict' | 'not_found' | 'failed'>
  resetUpdateError(botId: string): void
  onForegroundReturn(): void
}

export function createBotsStore(options: BotsStoreOptions = {}): BotsStore {
  const pageSize = options.pageSize ?? DEFAULT_PAGE_SIZE
  const subscribeDebounceMs = options.subscribeDebounceMs ?? DEFAULT_SUBSCRIBE_DEBOUNCE_MS
  const pollIntervalMs = options.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS
  const maxPollTicks = options.maxPollTicks ?? DEFAULT_MAX_POLL_TICKS
  const nextCallRef = options.callRefFactory ?? createCallRef

  const listeners = new Set<() => void>()
  // Isolated per-(networkId, botId) composer drafts so network switches never mix or leak drafts.
  const draftsByScope = new Map<string, BotComposerState>()
  // Synchronous single-flight guards preventing double-click or re-entrant write submission.
  const inFlightSends = new Set<string>()
  const inFlightDecisions = new Set<string>()
  const inFlightUpdates = new Set<string>()
  const inFlightReconciles = new Set<string>()
  let createInFlight = false

  let transport: BotsTransport | null = null
  let unsubscribeTransport: (() => void) | null = null
  let debounceTimer: ReturnType<typeof setTimeout> | null = null
  let pollTimer: ReturnType<typeof setTimeout> | null = null
  let pollTicks = 0
  let sessionEpoch = 0
  let seq = 0
  let latestNodesAppliedSeq = 0
  let latestListAppliedSeq = 0
  let latestListWriteSeq = 0
  const latestThreadAppliedSeq = new Map<string, number>()
  const botWriteSeq = new Map<string, number>()
  const botWriteProfiles = new Map<string, BotProfile>()
  const botAckMessages = new Map<string, Set<string>>()
  const botDecidedProposals = new Map<string, Map<string, BotProposal>>()

  let state: BotsState = {
    connected: false,
    networkId: null,
    bots: [],
    nodes: [],
    nodesLoading: false,
    nodesError: null,
    listLoading: false,
    listError: null,
    selectedBotId: null,
    threads: {},
    composers: {},
    proposalDecisions: {},
    createState: emptyCreateState(),
    updateStateByBot: {},
  }

  function emit() {
    for (const listener of listeners) listener()
  }

  function setState(updater: (prev: BotsState) => BotsState) {
    state = updater(state)
    emit()
    syncPolling()
  }

  function clearTimers() {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer)
      debounceTimer = null
    }
    if (pollTimer !== null) {
      clearTimeout(pollTimer)
      pollTimer = null
    }
  }

  function isActiveSession(epoch: number, expectedTransport: BotsTransport | null): expectedTransport is BotsTransport {
    return epoch === sessionEpoch && expectedTransport !== null && transport === expectedTransport && expectedTransport.isCurrent()
  }

  function getComposer(botId: string): BotComposerState {
    return state.composers[botId] ?? emptyComposerState()
  }

  function updateComposer(botId: string, updater: (prev: BotComposerState) => BotComposerState) {
    const netId = state.networkId
    const prev = state.composers[botId] ?? emptyComposerState()
    const next = updater(prev)
    if (netId) {
      draftsByScope.set(draftScopeKey(netId, botId), next)
    }
    setState((current) => ({
      ...current,
      composers: { ...current.composers, [botId]: next },
    }))
  }

  function restoreComposersForNetwork(networkId: string): Record<string, BotComposerState> {
    const prefix = `${networkId}:`
    const restored: Record<string, BotComposerState> = {}
    for (const [key, value] of draftsByScope.entries()) {
      if (key.startsWith(prefix)) {
        const botId = key.slice(prefix.length)
        restored[botId] = {
          ...value,
          sending: false,
          reconciling: false,
          reconciled: false,
          uncertain: value.uncertain || value.sending,
          error: value.sending ? '连接已断开。请刷新，查看消息是否已送达。' : value.error,
        }
      }
    }
    return restored
  }

  function guardsForBot(botId: string) {
    let ackSet = botAckMessages.get(botId)
    if (!ackSet) {
      ackSet = new Set()
      botAckMessages.set(botId, ackSet)
    }
    let decided = botDecidedProposals.get(botId)
    if (!decided) {
      decided = new Map()
      botDecidedProposals.set(botId, decided)
    }
    return { ackSet, decided }
  }

  function syncPolling() {
    if (pollTimer !== null) {
      clearTimeout(pollTimer)
      pollTimer = null
    }
    if (!transport || !state.connected || !state.selectedBotId) return
    const activeThread = state.threads[state.selectedBotId]?.thread
    if (!threadHasActiveWork(activeThread)) {
      pollTicks = 0
      return
    }
    if (pollTicks >= maxPollTicks) return
    const activeBotId = state.selectedBotId
    const epoch = sessionEpoch
    const activeTransport = transport
    pollTimer = setTimeout(() => {
      pollTimer = null
      if (!isActiveSession(epoch, activeTransport)) return
      if (state.selectedBotId !== activeBotId) return
      pollTicks += 1
      void refreshThread(activeBotId, { background: true })
    }, pollIntervalMs)
  }

  function scheduleSubscribedRefresh() {
    if (!transport || !state.connected) return
    if (debounceTimer !== null) return
    const epoch = sessionEpoch
    const activeTransport = transport
    debounceTimer = setTimeout(() => {
      debounceTimer = null
      if (!isActiveSession(epoch, activeTransport)) return
      pollTicks = 0
      void refreshAll({ background: true })
    }, subscribeDebounceMs)
  }

  function setTransport(next: BotsTransport | null) {
    if (
      next &&
      transport &&
      next.networkId === transport.networkId &&
      next.generation === transport.generation &&
      next.rpc === transport.rpc
    ) {
      return
    }
    unsubscribeTransport?.()
    unsubscribeTransport = null
    clearTimers()
    sessionEpoch += 1
    transport = next
    pollTicks = 0

    latestNodesAppliedSeq = 0
    latestListAppliedSeq = 0
    latestListWriteSeq = 0
    latestThreadAppliedSeq.clear()
    botWriteSeq.clear()
    botWriteProfiles.clear()
    botAckMessages.clear()
    botDecidedProposals.clear()
    inFlightSends.clear()
    inFlightDecisions.clear()
    inFlightUpdates.clear()
    inFlightReconciles.clear()
    createInFlight = false

    if (!next) {
      setState(() => ({
        connected: false,
        networkId: null,
        bots: [],
        nodes: [],
        nodesLoading: false,
        nodesError: null,
        listLoading: false,
        listError: null,
        selectedBotId: null,
        threads: {},
        composers: {},
        proposalDecisions: {},
        createState: emptyCreateState(),
        updateStateByBot: {},
      }))
      return
    }

    const networkChanged = state.networkId !== next.networkId
    if (networkChanged) {
      setState(() => ({
        connected: true,
        networkId: next.networkId,
        bots: [],
        nodes: [],
        nodesLoading: true,
        nodesError: null,
        listLoading: true,
        listError: null,
        selectedBotId: null,
        threads: {},
        composers: restoreComposersForNetwork(next.networkId),
        proposalDecisions: {},
        createState: emptyCreateState(),
        updateStateByBot: {},
      }))
    } else {
      setState((prev) => ({
        ...prev,
        connected: true,
        composers: restoreComposersForNetwork(next.networkId),
      }))
    }

    const epoch = sessionEpoch
    unsubscribeTransport = next.subscribe((event: ChangedEvent) => {
      if (!isActiveSession(epoch, next)) return
      if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records' || event.type === 'session_digest') {
        scheduleSubscribedRefresh()
      }
    })

    void refreshAll({ background: !networkChanged })
  }

  function reconcileCreateFromBots(
    bots: readonly BotProfile[],
    allowMarkNotFound: boolean,
  ): { outcome: 'applied'; bot: BotProfile } | { outcome: 'not_found' } | null {
    const cs = state.createState
    if (!cs.uncertain || !cs.pendingRequest) return null
    const matched = bots.find((b) => b.call_ref === cs.pendingRequest?.call_ref)
    if (matched) {
      setState((prev) => ({
        ...prev,
        selectedBotId: matched.bot_id,
        createState: {
          ...emptyCreateState(),
          reconciledBot: matched,
        },
      }))
      return { outcome: 'applied', bot: matched }
    }
    if (!allowMarkNotFound) return null
    setState((prev) => ({
      ...prev,
      createState: {
        ...prev.createState,
        reconciled: true,
        reconciling: false,
        error: '暂时没看到这个 Bot，可以重试创建。',
      },
    }))
    return { outcome: 'not_found' }
  }

  function reconcileThreadOperations(
    botId: string,
    thread: BotThread,
    replicaLagging: boolean,
    allowMarkNotFound: boolean,
  ) {
    if (replicaLagging) return

    // 1. Reconcile uncertain bot_send.
    const composer = state.composers[botId]
    if (composer?.uncertain && composer.pendingRequest) {
      const received = thread.messages.some(
        (message) => message.role === 'user' && message.call_ref === composer.pendingRequest?.call_ref,
      )
      if (received) {
        updateComposer(botId, (prev) => ({
          ...emptyComposerState(),
          intent: prev.intent,
        }))
      } else if (allowMarkNotFound) {
        updateComposer(botId, (prev) => ({
          ...prev,
          reconciled: true,
          reconciling: false,
          error: '暂时没看到这条消息，可以重试发送。',
        }))
      }
    }

    // 2. Reconcile uncertain bot_update.
    const updateState = state.updateStateByBot[botId]
    if (updateState?.uncertain && updateState.pendingRequest) {
      const pending = updateState.pendingRequest
      if (thread.bot.revision !== pending.revision) {
        if (thread.bot.call_ref === pending.call_ref && botProfileMatchesUpdate(thread.bot, pending)) {
          setState((prev) => ({
            ...prev,
            updateStateByBot: { ...prev.updateStateByBot, [botId]: emptyUpdateState() },
          }))
        } else {
          setState((prev) => ({
            ...prev,
            updateStateByBot: {
              ...prev.updateStateByBot,
              [botId]: {
                ...emptyUpdateState(),
                error: '其他设备已更新这个 Bot。请查看最新设置后再保存。',
              },
            },
          }))
        }
      } else if (allowMarkNotFound) {
        setState((prev) => ({
          ...prev,
          updateStateByBot: {
            ...prev.updateStateByBot,
            [botId]: {
              ...prev.updateStateByBot[botId],
              reconciled: true,
              reconciling: false,
              error: '暂时没看到这次更改，可以重试保存。',
            },
          },
        }))
      }
    }

    // 3. Reconcile uncertain bot_decide proposals for this bot.
    const proposalPrefix = `${botId}:`
    const proposalById = new Map<string, BotProposal>()
    for (const message of thread.messages) {
      for (const proposal of message.proposals) {
        proposalById.set(proposal.proposal_id, proposal)
      }
    }
    const updates: Record<string, ProposalDecisionState> = {}
    let hasProposalUpdates = false
    for (const [key, entry] of Object.entries(state.proposalDecisions)) {
      if (!key.startsWith(proposalPrefix) || !entry.uncertain || !entry.pendingRequest) continue
      const proposalId = key.slice(proposalPrefix.length)
      const latest = proposalById.get(proposalId)
      if (latest && latest.state !== 'pending') {
        updates[key] = emptyProposalDecisionState()
        hasProposalUpdates = true
      } else if (allowMarkNotFound && latest && latest.state === 'pending') {
        updates[key] = {
          ...entry,
          reconciled: true,
          reconciling: false,
          error: '这份草稿还在等待确认，可以重试。',
        }
        hasProposalUpdates = true
      }
    }
    if (hasProposalUpdates) {
      setState((prev) => ({
        ...prev,
        proposalDecisions: { ...prev.proposalDecisions, ...updates },
      }))
    }
  }

  async function refreshNodes(): Promise<boolean> {
    const active = transport
    const epoch = sessionEpoch
    if (!active) return false
    const reqSeq = ++seq
    setState((prev) => ({ ...prev, nodesLoading: true }))
    try {
      const nodes = await listNodes(active.rpc)
      if (!isActiveSession(epoch, active)) return false
      if (reqSeq < latestNodesAppliedSeq) return false
      latestNodesAppliedSeq = reqSeq
      setState((prev) => ({ ...prev, nodes, nodesLoading: false, nodesError: null }))
      return true
    } catch (error) {
      if (!isActiveSession(epoch, active)) return false
      if (reqSeq < latestNodesAppliedSeq) return false
      setState((prev) => ({
        ...prev,
        nodesLoading: false,
        nodesError: botErrorMessage(error, '刷新节点列表'),
      }))
      return false
    }
  }

  async function refreshBots(opts: { background?: boolean } = {}): Promise<boolean> {
    const active = transport
    const epoch = sessionEpoch
    if (!active) return false
    const reqSeq = ++seq
    if (!opts.background) {
      setState((prev) => ({ ...prev, listLoading: true, listError: null }))
    }
    try {
      const incoming = await listBots(active.rpc)
      if (!isActiveSession(epoch, active)) return false
      if (reqSeq < latestListAppliedSeq) return false
      latestListAppliedSeq = reqSeq

      // Guard against a read started before a write (or hitting a lagging replica) dropping newly created/updated bots.
      let merged = incoming
      if (reqSeq < latestListWriteSeq || botWriteProfiles.size > 0) {
        const byId = new Map(incoming.map((b) => [b.bot_id, b]))
        for (const [botId, writeProfile] of botWriteProfiles.entries()) {
          const wSeq = botWriteSeq.get(botId) ?? 0
          const serverItem = byId.get(botId)
          if (!serverItem) {
            if (reqSeq < wSeq || writeProfile.updated_at_ms > 0) {
              byId.set(botId, writeProfile)
            }
          } else if (serverItem.revision === writeProfile.revision || serverItem.updated_at_ms > writeProfile.updated_at_ms) {
            botWriteProfiles.delete(botId)
          } else if (serverItem.updated_at_ms < writeProfile.updated_at_ms || reqSeq < wSeq) {
            byId.set(botId, writeProfile)
          }
        }
        merged = sortBotsByActivity([...byId.values()])
      }

      const nextSelected =
        state.selectedBotId && merged.some((b) => b.bot_id === state.selectedBotId)
          ? state.selectedBotId
          : (merged[0]?.bot_id ?? null)

      setState((prev) => ({
        ...prev,
        bots: merged,
        listLoading: false,
        listError: null,
        selectedBotId: nextSelected,
      }))

      if (state.createState.uncertain && state.createState.pendingRequest) {
        reconcileCreateFromBots(merged, !opts.background)
      }

      if (nextSelected && !state.threads[nextSelected]?.thread && !state.threads[nextSelected]?.loading) {
        void refreshThread(nextSelected)
      }
      return true
    } catch (error) {
      if (!isActiveSession(epoch, active)) return false
      if (reqSeq < latestListAppliedSeq) return false
      setState((prev) => ({
        ...prev,
        listLoading: false,
        listError: botErrorMessage(error, opts.background && prev.bots.length > 0 ? '刷新 Bot 列表' : '读取 Bot 列表'),
      }))
      return false
    }
  }

  async function refreshThread(botId: string, opts: { background?: boolean } = {}): Promise<boolean> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !botId) return false
    const reqSeq = ++seq

    setState((prev) => {
      const existing = prev.threads[botId] ?? emptyThreadState()
      return {
        ...prev,
        threads: {
          ...prev.threads,
          [botId]: {
            ...existing,
            loading: !opts.background && !existing.thread,
            refreshing: Boolean(existing.thread),
            error: opts.background ? existing.error : null,
          },
        },
      }
    })

    try {
      const incoming = await getBot(active.rpc, botId, { limit: pageSize })
      if (!isActiveSession(epoch, active)) return false
      const applied = latestThreadAppliedSeq.get(botId) ?? 0
      const writeSeq = botWriteSeq.get(botId) ?? 0
      // Drop stale reads that started before a newer applied response or before a write completed.
      if (reqSeq < applied || reqSeq < writeSeq) return false
      latestThreadAppliedSeq.set(botId, reqSeq)

      const { ackSet, decided } = guardsForBot(botId)
      const writeProfile = botWriteProfiles.get(botId) ?? null
      const merged = mergeThreadRead(state.threads[botId], incoming, {
        authoritativeMessageIds: ackSet,
        decidedProposals: decided,
        writeProfile,
      })
      if (writeProfile && merged.thread.bot.revision === incoming.bot.revision && !merged.replicaLagging) {
        botWriteProfiles.delete(botId)
      }

      setState((prev) => ({
        ...prev,
        bots: upsertBotProfile(prev.bots, merged.thread.bot),
        threads: {
          ...prev.threads,
          [botId]: {
            thread: merged.thread,
            loading: false,
            refreshing: false,
            loadingOlder: prev.threads[botId]?.loadingOlder ?? false,
            error: null,
            olderError: prev.threads[botId]?.olderError ?? null,
            loadedOlder: merged.loadedOlder,
            replicaLagging: merged.replicaLagging,
          },
        },
      }))

      reconcileThreadOperations(botId, merged.thread, merged.replicaLagging, !opts.background)
      return true
    } catch (error) {
      if (!isActiveSession(epoch, active)) return false
      const applied = latestThreadAppliedSeq.get(botId) ?? 0
      if (reqSeq < applied) return false
      setState((prev) => {
        const existing = prev.threads[botId] ?? emptyThreadState()
        return {
          ...prev,
          threads: {
            ...prev.threads,
            [botId]: {
              ...existing,
              loading: false,
              refreshing: false,
              error: botErrorMessage(error, existing.thread ? '刷新 Bot 对话' : '读取 Bot 对话'),
            },
          },
        }
      })
      return false
    }
  }

  async function refreshAll(opts: { background?: boolean } = {}): Promise<void> {
    const activeBot = state.selectedBotId
    await Promise.all([
      refreshNodes(),
      refreshBots(opts),
      activeBot ? refreshThread(activeBot, opts) : Promise.resolve(),
    ])
  }

  async function selectBot(botId: string | null): Promise<void> {
    pollTicks = 0
    setState((prev) => ({ ...prev, selectedBotId: botId }))
    if (botId && transport) {
      await refreshThread(botId, { background: Boolean(state.threads[botId]?.thread) })
    }
  }

  async function loadOlderMessages(botId: string): Promise<void> {
    const active = transport
    const epoch = sessionEpoch
    if (!active) return
    const current = state.threads[botId]
    const before = current?.thread?.next_before
    if (!current?.thread || !before || current.loadingOlder) return

    setState((prev) => {
      const entry = prev.threads[botId]
      if (!entry) return prev
      return {
        ...prev,
        threads: { ...prev.threads, [botId]: { ...entry, loadingOlder: true, olderError: null } },
      }
    })

    try {
      const older = await getBot(active.rpc, botId, { before, limit: pageSize })
      if (!isActiveSession(epoch, active)) return
      setState((prev) => {
        const entry = prev.threads[botId]
        if (!entry?.thread) return prev
        // Verify cursor did not change out from under us.
        if (entry.thread.next_before !== before) {
          return {
            ...prev,
            threads: { ...prev.threads, [botId]: { ...entry, loadingOlder: false } },
          }
        }
        const existingIds = new Set(entry.thread.messages.map((m) => m.message_id))
        const prepended = older.messages.filter((m) => !existingIds.has(m.message_id))
        return {
          ...prev,
          threads: {
            ...prev.threads,
            [botId]: {
              ...entry,
              loadingOlder: false,
              olderError: null,
              loadedOlder: true,
              thread: {
                ...entry.thread,
                messages: [...prepended, ...entry.thread.messages],
                next_before: older.next_before ?? null,
              },
            },
          },
        }
      })
    } catch (error) {
      if (!isActiveSession(epoch, active)) return
      setState((prev) => {
        const entry = prev.threads[botId]
        if (!entry) return prev
        return {
          ...prev,
          threads: {
            ...prev.threads,
            [botId]: { ...entry, loadingOlder: false, olderError: botErrorMessage(error, '加载更早消息') },
          },
        }
      })
    }
  }

  function setDraftText(botId: string, text: string) {
    updateComposer(botId, (prev) => {
      // Hold exact original draft and call_ref locked during uncertain or in-flight send.
      if (prev.uncertain || prev.sending || prev.reconciling) return prev
      return {
        ...prev,
        text,
        error: null,
      }
    })
  }

  function setDraftIntent(botId: string, intent: BotSendIntent) {
    updateComposer(botId, (prev) => {
      if (prev.uncertain || prev.sending || prev.reconciling) return prev
      return {
        ...prev,
        intent,
        error: null,
      }
    })
  }

  function clearSendError(botId: string) {
    updateComposer(botId, (prev) => {
      // Never lose original call_ref or uncertain warning by dismissing an error.
      if (prev.uncertain) return prev
      return {
        ...prev,
        error: null,
      }
    })
  }

  async function reconcileSend(botId: string): Promise<'applied' | 'not_found' | 'failed'> {
    const active = transport
    const epoch = sessionEpoch
    const guardKey = `send:${botId}`
    const current = getComposer(botId)
    if (!active || !current.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.sending || current.reconciling) return 'failed'

    inFlightReconciles.add(guardKey)
    updateComposer(botId, (prev) => ({ ...prev, reconciling: true }))
    try {
      const ok = await refreshThread(botId, { background: false })
      if (!isActiveSession(epoch, active)) return 'failed'
      const after = getComposer(botId)
      if (!ok) {
        updateComposer(botId, (prev) => ({
          ...prev,
          reconciling: false,
          reconciled: false,
          error: '刷新确认失败，无法判断消息是否已收到，请稍后重试刷新。',
        }))
        return 'failed'
      }
      if (!after.uncertain) return 'applied'
      return after.reconciled ? 'not_found' : 'failed'
    } finally {
      inFlightReconciles.delete(guardKey)
      if (isActiveSession(epoch, active)) {
        const latest = getComposer(botId)
        if (latest.reconciling) {
          updateComposer(botId, (prev) => ({ ...prev, reconciling: false }))
        }
      }
    }
  }

  function applyAuthoritativeThreadWrite(botId: string, returned: BotThread, writeSeq: number) {
    const { ackSet, decided } = guardsForBot(botId)
    for (const msg of returned.messages) {
      ackSet.add(msg.message_id)
      for (const proposal of msg.proposals) {
        if (proposal.state !== 'pending') {
          decided.set(proposal.proposal_id, proposal)
        }
      }
    }
    latestListWriteSeq = Math.max(latestListWriteSeq, writeSeq)
    botWriteSeq.set(botId, writeSeq)
    botWriteProfiles.set(botId, returned.bot)
    latestThreadAppliedSeq.set(botId, writeSeq)

    const existing = state.threads[botId]
    // Preserve older paginated history without clearing replica-lag guards (those clear only when bot_get confirms).
    const merged = mergeThreadRead(existing, returned, {
      authoritativeMessageIds: new Set<string>(),
      decidedProposals: new Map<string, BotProposal>(),
      writeProfile: null,
    })

    setState((prev) => ({
      ...prev,
      bots: upsertBotProfile(prev.bots, returned.bot),
      threads: {
        ...prev.threads,
        [botId]: {
          thread: merged.thread,
          loading: false,
          refreshing: false,
          loadingOlder: prev.threads[botId]?.loadingOlder ?? false,
          error: null,
          olderError: prev.threads[botId]?.olderError ?? null,
          loadedOlder: merged.loadedOlder,
          replicaLagging: false,
        },
      },
    }))
  }

  async function sendMessage(botId: string): Promise<BotThread | null> {
    const active = transport
    const epoch = sessionEpoch
    if (!active) {
      updateComposer(botId, (prev) => ({ ...prev, error: '当前离线，连上设备后再发送。' }))
      return null
    }
    const current = getComposer(botId)
    if (inFlightSends.has(botId) || current.sending || current.reconciling) return null

    let request: BotSendInput

    if (current.uncertain && current.pendingRequest) {
      if (current.acceptingNode !== active.nodeId) {
        updateComposer(botId, (prev) => ({
          ...prev,
          error: '原设备还没有同步这条消息。请连接原设备检查发送状态，再决定是否重试。',
        }))
        return null
      }
      if (!current.reconciled) {
        updateComposer(botId, (prev) => ({
          ...prev,
          error: '请先刷新，查看消息是否已送达。',
        }))
        return null
      }
      // Replay exact original request & call_ref without modification.
      request = { ...current.pendingRequest }
    } else {
      const content = current.text.trim()
      if (!content) return null
      request = {
        bot_id: botId,
        content,
        call_ref: nextCallRef(),
        intent: current.intent,
      }
    }

    inFlightSends.add(botId)
    updateComposer(botId, (prev) => ({
      ...prev,
      sending: true,
      error: null,
      reconciled: false,
      reconciling: false,
      acceptingNode: active.nodeId,
      pendingCallRef: request.call_ref,
      pendingRequest: request,
    }))

    try {
      const returned = await sendBotMessage(active.rpc, request)
      if (!isActiveSession(epoch, active)) return null
      const writeSeq = ++seq
      pollTicks = 0
      applyAuthoritativeThreadWrite(botId, returned, writeSeq)
      updateComposer(botId, (prev) => ({
        ...emptyComposerState(),
        intent: prev.intent,
      }))
      return returned
    } catch (error) {
      if (!isActiveSession(epoch, active)) return null
      const uncertain = isUncertainWriteError(error)
      updateComposer(botId, (prev) => ({
        ...prev,
        sending: false,
        error: uncertain
          ? `${botErrorMessage(error, '发送消息')}草稿已保留。请先刷新，查看消息是否已送达。`
          : botErrorMessage(error, '发送消息'),
        uncertain,
        reconciled: false,
        reconciling: false,
        // Retain exact request & call_ref on uncertain failure; clear on definite rejection.
        acceptingNode: uncertain ? active.nodeId : null,
        pendingCallRef: uncertain ? request.call_ref : null,
        pendingRequest: uncertain ? request : null,
      }))
      return null
    } finally {
      inFlightSends.delete(botId)
    }
  }

  async function decideProposal(
    botId: string,
    proposalId: string,
    decision: BotProposalDecision,
    draft?: TicketDraft,
  ): Promise<BotThread | null> {
    const active = transport
    const epoch = sessionEpoch
    const key = decisionKey(botId, proposalId)
    if (!active) {
      setState((prev) => ({
        ...prev,
        proposalDecisions: {
          ...prev.proposalDecisions,
          [key]: {
            ...(prev.proposalDecisions[key] ?? emptyProposalDecisionState()),
            error: '当前离线，连上设备后再操作。',
          },
        },
      }))
      return null
    }

    const existingDecision = state.proposalDecisions[key] ?? emptyProposalDecisionState()
    if (inFlightDecisions.has(key) || existingDecision.busy || existingDecision.reconciling) return null

    let request: BotDecideInput

    if (existingDecision.uncertain && existingDecision.pendingRequest) {
      if (existingDecision.pendingRequest.decision !== decision) {
        setState((prev) => ({
          ...prev,
          proposalDecisions: {
            ...prev.proposalDecisions,
            [key]: {
              ...existingDecision,
              error: '请先刷新，查看上次提交是否成功。',
            },
          },
        }))
        return null
      }
      if (!existingDecision.reconciled) {
        setState((prev) => ({
          ...prev,
          proposalDecisions: {
            ...prev.proposalDecisions,
            [key]: {
              ...existingDecision,
              error: '请先刷新，查看工单是否已派发。',
            },
          },
        }))
        return null
      }
      // Replay exact held request & call_ref without allowing edited draft or changed decision.
      request =
        existingDecision.pendingRequest.decision === 'dispatch'
          ? {
              ...existingDecision.pendingRequest,
              draft: cloneTicketDraft(existingDecision.pendingRequest.draft),
            }
          : { ...existingDecision.pendingRequest }
    } else {
      const thread = state.threads[botId]?.thread
      const targetProposal = thread?.messages.flatMap((m) => m.proposals).find((p) => p.proposal_id === proposalId)
      const resumeRef = decision === 'dispatch' && targetProposal?.state === 'dispatching'
        ? targetProposal.decision_ref
        : null
      if (!targetProposal || (targetProposal.state !== 'pending' && !resumeRef)) {
        setState((prev) => ({
          ...prev,
          proposalDecisions: {
            ...prev.proposalDecisions,
            [key]: {
              ...existingDecision,
              error: '这项任务提议已处理，不能重复提交。',
              uncertain: false,
              reconciled: false,
              pendingRequest: null,
              callRef: null,
            },
          },
        }))
        return null
      }

      const callRef = resumeRef ?? nextCallRef()
      request =
        decision === 'dispatch'
          ? {
              bot_id: botId,
              proposal_id: proposalId,
              call_ref: callRef,
              decision: 'dispatch',
              draft: cloneTicketDraft(resumeRef ? targetProposal.draft : draft ?? targetProposal.draft),
            }
          : {
              bot_id: botId,
              proposal_id: proposalId,
              call_ref: callRef,
              decision: 'dismiss',
            }
    }

    inFlightDecisions.add(key)
    setState((prev) => ({
      ...prev,
      proposalDecisions: {
        ...prev.proposalDecisions,
        [key]: {
          busy: true,
          decision: request.decision,
          callRef: request.call_ref,
          pendingRequest: request,
          error: null,
          uncertain: existingDecision.uncertain,
          reconciled: false,
          reconciling: false,
        },
      },
    }))

    try {
      const returned = await decideBotProposal(active.rpc, request)

      if (!isActiveSession(epoch, active)) return null
      const writeSeq = ++seq
      pollTicks = 0
      applyAuthoritativeThreadWrite(botId, returned, writeSeq)
      setState((prev) => ({
        ...prev,
        proposalDecisions: {
          ...prev.proposalDecisions,
          [key]: emptyProposalDecisionState(),
        },
      }))
      return returned
    } catch (error) {
      if (!isActiveSession(epoch, active)) return null
      const uncertain = isUncertainWriteError(error)
      setState((prev) => ({
        ...prev,
        proposalDecisions: {
          ...prev.proposalDecisions,
          [key]: {
            busy: false,
            decision: uncertain ? request.decision : null,
            callRef: uncertain ? request.call_ref : null,
            pendingRequest: uncertain ? request : null,
            error: uncertain
              ? `${botErrorMessage(error, request.decision === 'dispatch' ? '派发工单' : '忽略提议')}请先刷新，查看草稿处理结果。`
              : botErrorMessage(error, request.decision === 'dispatch' ? '派发工单' : '忽略提议'),
            uncertain,
            reconciled: false,
            reconciling: false,
          },
        },
      }))
      return null
    } finally {
      inFlightDecisions.delete(key)
    }
  }

  async function reconcileProposal(botId: string, proposalId: string): Promise<'applied' | 'not_found' | 'failed'> {
    const active = transport
    const epoch = sessionEpoch
    const key = decisionKey(botId, proposalId)
    const guardKey = `proposal:${key}`
    const current = state.proposalDecisions[key]
    if (!active || !current?.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return 'failed'

    inFlightReconciles.add(guardKey)
    setState((prev) => ({
      ...prev,
      proposalDecisions: {
        ...prev.proposalDecisions,
        [key]: { ...prev.proposalDecisions[key], reconciling: true },
      },
    }))
    try {
      const ok = await refreshThread(botId, { background: false })
      if (!isActiveSession(epoch, active)) return 'failed'
      const after = state.proposalDecisions[key]
      if (!ok) {
        setState((prev) => ({
          ...prev,
          proposalDecisions: {
            ...prev.proposalDecisions,
            [key]: {
              ...prev.proposalDecisions[key],
              reconciling: false,
              reconciled: false,
              error: '刷新确认失败，无法确认提议状态，请稍后重试刷新。',
            },
          },
        }))
        return 'failed'
      }
      if (!after?.uncertain) return 'applied'
      return after.reconciled ? 'not_found' : 'failed'
    } finally {
      inFlightReconciles.delete(guardKey)
      if (isActiveSession(epoch, active) && state.proposalDecisions[key]?.reconciling) {
        setState((prev) => ({
          ...prev,
          proposalDecisions: {
            ...prev.proposalDecisions,
            [key]: { ...prev.proposalDecisions[key], reconciling: false },
          },
        }))
      }
    }
  }

  function clearProposalError(botId: string, proposalId: string) {
    const key = decisionKey(botId, proposalId)
    setState((prev) => {
      const existing = prev.proposalDecisions[key]
      // Never drop uncertain state or original call_ref on dismiss.
      if (!existing || existing.uncertain) return prev
      return {
        ...prev,
        proposalDecisions: { ...prev.proposalDecisions, [key]: emptyProposalDecisionState() },
      }
    })
  }

  async function createBotAction(input: Omit<BotCreateInput, 'call_ref'>): Promise<BotProfile | null> {
    const active = transport
    const epoch = sessionEpoch
    if (!active) {
      setState((prev) => ({ ...prev, createState: { ...prev.createState, error: '当前离线，连上设备后再创建。' } }))
      return null
    }
    const current = state.createState
    if (createInFlight || current.busy || current.reconciling) return null

    let request: BotCreateInput

    if (current.uncertain && current.pendingRequest) {
      if (!current.reconciled) {
        setState((prev) => ({
          ...prev,
          createState: {
            ...prev.createState,
            error: '请先刷新列表，查看 Bot 是否已创建。',
          },
        }))
        return null
      }
      request = { ...current.pendingRequest }
    } else {
      request = {
        call_ref: nextCallRef(),
        name: input.name,
        instructions: input.instructions,
        memory: input.memory,
        project: input.project,
        agent: input.agent,
        model: input.model,
        target_node: input.target_node,
        cwd: input.cwd,
      }
    }

    createInFlight = true
    setState((prev) => ({
      ...prev,
      createState: {
        busy: true,
        error: null,
        uncertain: current.uncertain,
        reconciled: false,
        reconciling: false,
        pendingCallRef: request.call_ref,
        pendingRequest: request,
        reconciledBot: null,
      },
    }))
    try {
      const profile = await createBot(active.rpc, request)
      if (!isActiveSession(epoch, active)) return null
      const writeSeq = ++seq
      latestListWriteSeq = Math.max(latestListWriteSeq, writeSeq)
      botWriteSeq.set(profile.bot_id, writeSeq)
      botWriteProfiles.set(profile.bot_id, profile)
      setState((prev) => ({
        ...prev,
        bots: upsertBotProfile(prev.bots, profile),
        selectedBotId: profile.bot_id,
        createState: emptyCreateState(),
      }))
      void refreshThread(profile.bot_id)
      return profile
    } catch (error) {
      if (!isActiveSession(epoch, active)) return null
      const uncertain = isUncertainWriteError(error)
      setState((prev) => ({
        ...prev,
        createState: {
          busy: false,
          error: uncertain
            ? `${botErrorMessage(error, '创建 Bot')}请刷新列表，查看 Bot 是否已创建。`
            : botErrorMessage(error, '创建 Bot'),
          uncertain,
          reconciled: false,
          reconciling: false,
          pendingCallRef: uncertain ? request.call_ref : null,
          pendingRequest: uncertain ? request : null,
          reconciledBot: null,
        },
      }))
      return null
    } finally {
      createInFlight = false
    }
  }

  async function reconcileCreate(): Promise<
    { outcome: 'applied'; bot: BotProfile } | { outcome: 'not_found' } | { outcome: 'failed' }
  > {
    const active = transport
    const epoch = sessionEpoch
    const guardKey = 'create'
    const current = state.createState
    if (!active || !current.uncertain || !current.pendingRequest) return { outcome: 'failed' }
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return { outcome: 'failed' }

    inFlightReconciles.add(guardKey)
    setState((prev) => ({
      ...prev,
      createState: { ...prev.createState, reconciling: true },
    }))
    try {
      const ok = await refreshBots({ background: false })
      if (!isActiveSession(epoch, active)) return { outcome: 'failed' }
      if (!ok) {
        setState((prev) => ({
          ...prev,
          createState: {
            ...prev.createState,
            reconciling: false,
            reconciled: false,
            error: '刷新 Bot 列表失败，无法确认是否已创建，请稍后重试刷新。',
          },
        }))
        return { outcome: 'failed' }
      }
      const after = state.createState
      if (!after.uncertain && after.reconciledBot) {
        return { outcome: 'applied', bot: after.reconciledBot }
      }
      return after.reconciled ? { outcome: 'not_found' } : { outcome: 'failed' }
    } finally {
      inFlightReconciles.delete(guardKey)
      if (isActiveSession(epoch, active) && state.createState.reconciling) {
        setState((prev) => ({
          ...prev,
          createState: { ...prev.createState, reconciling: false },
        }))
      }
    }
  }

  function resetCreateError() {
    setState((prev) => {
      // Never clear uncertain state or pending call_ref on dismiss/re-open.
      if (prev.createState.uncertain) return prev
      return {
        ...prev,
        createState: emptyCreateState(),
      }
    })
  }

  async function updateBotAction(input: Omit<BotUpdateInput, 'call_ref'>): Promise<BotProfile | null> {
    const active = transport
    const epoch = sessionEpoch
    const botId = input.bot_id
    const current = state.updateStateByBot[botId]
    if (!active) {
      setState((prev) => ({
        ...prev,
        updateStateByBot: {
          ...prev.updateStateByBot,
          [botId]: {
            ...(current ?? emptyUpdateState()),
            busy: false,
            error: '当前离线，连上设备后再保存。',
          },
        },
      }))
      return null
    }
    if (inFlightUpdates.has(botId) || current?.busy || current?.reconciling) return null

    let request: BotUpdateInput
    if (current?.uncertain && current.pendingRequest) {
      if (!current.reconciled) {
        setState((prev) => ({
          ...prev,
          updateStateByBot: {
            ...prev.updateStateByBot,
            [botId]: {
              ...current,
              error: '请先刷新，查看更改是否已保存。',
            },
          },
        }))
        return null
      }
      // Replay exact original request, revision, and call_ref.
      request = { ...current.pendingRequest }
    } else {
      request = {
        call_ref: nextCallRef(),
        bot_id: input.bot_id,
        revision: input.revision,
        name: input.name,
        instructions: input.instructions,
        memory: input.memory,
        project: input.project,
        agent: input.agent,
        model: input.model,
        target_node: input.target_node,
        cwd: input.cwd,
      }
    }

    inFlightUpdates.add(botId)
    setState((prev) => ({
      ...prev,
      updateStateByBot: {
        ...prev.updateStateByBot,
        [botId]: {
          busy: true,
          error: null,
          uncertain: Boolean(current?.uncertain),
          reconciled: false,
          reconciling: false,
          pendingCallRef: request.call_ref,
          pendingRequest: request,
        },
      },
    }))

    try {
      const profile = await updateBot(active.rpc, request)
      if (!isActiveSession(epoch, active)) return null
      const writeSeq = ++seq
      latestListWriteSeq = Math.max(latestListWriteSeq, writeSeq)
      botWriteSeq.set(profile.bot_id, writeSeq)
      botWriteProfiles.set(profile.bot_id, profile)
      setState((prev) => {
        const existingThread = prev.threads[profile.bot_id]
        return {
          ...prev,
          bots: upsertBotProfile(prev.bots, profile),
          threads: existingThread?.thread
            ? {
                ...prev.threads,
                [profile.bot_id]: {
                  ...existingThread,
                  thread: { ...existingThread.thread, bot: profile },
                },
              }
            : prev.threads,
          updateStateByBot: {
            ...prev.updateStateByBot,
            [botId]: emptyUpdateState(),
          },
        }
      })
      return profile
    } catch (error) {
      if (!isActiveSession(epoch, active)) return null
      const uncertain = isUncertainWriteError(error)
      setState((prev) => ({
        ...prev,
        updateStateByBot: {
          ...prev.updateStateByBot,
          [botId]: {
            busy: false,
            error: uncertain
              ? `${botErrorMessage(error, '保存 Bot 设置')}请先刷新，查看设置是否已保存。`
              : botErrorMessage(error, '保存 Bot 设置'),
            uncertain,
            reconciled: false,
            reconciling: false,
            pendingCallRef: uncertain ? request.call_ref : null,
            pendingRequest: uncertain ? request : null,
          },
        },
      }))
      return null
    } finally {
      inFlightUpdates.delete(botId)
    }
  }

  async function reconcileUpdate(botId: string): Promise<'applied' | 'conflict' | 'not_found' | 'failed'> {
    const active = transport
    const epoch = sessionEpoch
    const guardKey = `update:${botId}`
    const current = state.updateStateByBot[botId]
    if (!active || !current?.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return 'failed'

    inFlightReconciles.add(guardKey)
    setState((prev) => ({
      ...prev,
      updateStateByBot: {
        ...prev.updateStateByBot,
        [botId]: { ...prev.updateStateByBot[botId], reconciling: true },
      },
    }))
    try {
      const ok = await refreshThread(botId, { background: false })
      if (!isActiveSession(epoch, active)) return 'failed'
      if (!ok) {
        setState((prev) => ({
          ...prev,
          updateStateByBot: {
            ...prev.updateStateByBot,
            [botId]: {
              ...prev.updateStateByBot[botId],
              reconciling: false,
              reconciled: false,
              error: '刷新确认失败，无法判断设置是否已保存，请稍后重试刷新。',
            },
          },
        }))
        return 'failed'
      }
      const after = state.updateStateByBot[botId]
      if (!after?.uncertain) {
        return after?.error ? 'conflict' : 'applied'
      }
      return after.reconciled ? 'not_found' : 'failed'
    } finally {
      inFlightReconciles.delete(guardKey)
      if (isActiveSession(epoch, active) && state.updateStateByBot[botId]?.reconciling) {
        setState((prev) => ({
          ...prev,
          updateStateByBot: {
            ...prev.updateStateByBot,
            [botId]: { ...prev.updateStateByBot[botId], reconciling: false },
          },
        }))
      }
    }
  }

  function resetUpdateError(botId: string) {
    setState((prev) => {
      const existing = prev.updateStateByBot[botId]
      // Never clear uncertain state or pending call_ref on dismiss/re-open.
      if (!existing || existing.uncertain) return prev
      return {
        ...prev,
        updateStateByBot: {
          ...prev.updateStateByBot,
          [botId]: emptyUpdateState(),
        },
      }
    })
  }

  function onForegroundReturn() {
    if (!transport || !state.connected) return
    pollTicks = 0
    void refreshAll({ background: true })
  }

  function dispose() {
    unsubscribeTransport?.()
    unsubscribeTransport = null
    clearTimers()
    transport = null
    listeners.clear()
  }

  return {
    getState: () => state,
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    setTransport,
    dispose,
    refreshAll,
    refreshBots,
    refreshNodes,
    selectBot,
    refreshThread,
    loadOlderMessages,
    setDraftText,
    setDraftIntent,
    clearSendError,
    reconcileSend,
    sendMessage,
    decideProposal,
    reconcileProposal,
    clearProposalError,
    createBot: createBotAction,
    reconcileCreate,
    resetCreateError,
    updateBot: updateBotAction,
    reconcileUpdate,
    resetUpdateError,
    onForegroundReturn,
  }
}
