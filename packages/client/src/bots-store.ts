// Shared network-scoped state controller for durable Bots, threads, pagination,
// per-bot drafts, per-operation idempotent call_refs, and replica-lag / stale-response guards.

import {
  botErrorMessage,
  botProfileMatchesUpdate,
  createBot,
  createCallRef,
  decideBotProposal,
  getBot,
  isTicketTerminal,
  isUncertainWriteError,
  listBots,
  proposalHasActiveWork,
  sendBotMessage,
  threadHasActiveWork,
  ticketRejectionMessage,
  updateBot,
  type BotCreateInput,
  type BotDecideInput,
  type BotMessage,
  type BotProfile,
  type BotProposal,
  type BotProposalDecision,
  type BotProposalState,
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
  // A button-issued command leaves the unsent composer draft alone.
  keepDraft?: boolean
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

const DEFAULT_PAGE_SIZE = 32
const DEFAULT_SUBSCRIBE_DEBOUNCE_MS = 200
const DEFAULT_POLL_INTERVAL_MS = 2500
const DEFAULT_MAX_POLL_TICKS = 40
const MAX_OLDER_PAGES_PER_REFRESH = 6
const MAX_RECONCILE_PAGE_WALKS = 5

function settledComposer(prev: BotComposerState): BotComposerState {
  return { ...emptyComposerState(), intent: prev.intent, text: prev.keepDraft ? prev.text : '' }
}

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

function emptyCreateState(): BotCreateState {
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

function emptyUpdateState(): BotUpdateState {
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

/** Keep the review surface identical to the request that would actually be resumed. */
export function proposalDraftForReview(
  local: TicketDraft,
  decision: ProposalDecisionState,
): TicketDraft {
  const pending = decision.pendingRequest
  return (decision.busy || decision.uncertain || decision.reconciling) &&
      pending?.decision === 'dispatch' && pending.draft
    ? pending.draft
    : local
}

function cloneTicketDraft(draft: TicketDraft): TicketDraft {
  return {
    ...(draft.depends_on?.length ? { depends_on: [...draft.depends_on] } : {}),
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

function releaseGuard(map: Map<string, number>, key: string, token: number) {
  if (map.get(key) === token) {
    map.delete(key)
  }
}

interface NetworkScopedPendingState {
  composers: Record<string, BotComposerState>
  proposalDecisions: Record<string, ProposalDecisionState>
  createState: BotCreateState
  updateStateByBot: Record<string, BotUpdateState>
  proposalPageCursors: Record<string, string>
}

interface ThreadPageSlice {
  messages: BotMessage[]
  nextBefore: string | null
  fetchedSeq: number
}

interface LoadedOlderPage extends ThreadPageSlice {
  readonly before: string
}

interface BotPaginationState {
  olderPages: LoadedOlderPage[]
  tail: ThreadPageSlice | null
}

function emptyNetworkScopedPendingState(): NetworkScopedPendingState {
  return {
    composers: {},
    proposalDecisions: {},
    createState: emptyCreateState(),
    updateStateByBot: {},
    proposalPageCursors: {},
  }
}

function downgradeComposerForSwitch(value: BotComposerState): BotComposerState | null {
  if (value.sending) {
    return {
      ...value,
      sending: false,
      reconciling: false,
      reconciled: false,
      uncertain: Boolean(value.pendingRequest),
      error: value.pendingRequest ? '连接已断开。请刷新，查看消息是否已送达。' : value.error,
    }
  }
  if (value.uncertain && value.pendingRequest) {
    return {
      ...value,
      sending: false,
      reconciling: false,
      reconciled: false,
      uncertain: true,
      error:
        value.reconciling || value.reconciled || !value.error
          ? '连接已断开。请刷新，查看消息是否已送达。'
          : value.error,
    }
  }
  if (value.text.length > 0 || value.intent !== 'chat') {
    return {
      ...emptyComposerState(),
      text: value.text,
      intent: value.intent,
    }
  }
  return null
}

function downgradeProposalDecisionForSwitch(value: ProposalDecisionState): ProposalDecisionState | null {
  if ((value.busy || value.uncertain) && value.pendingRequest) {
    const resetMsg = value.busy || value.reconciling || value.reconciled || !value.error
    return {
      ...value,
      busy: false,
      reconciling: false,
      reconciled: false,
      uncertain: true,
      error: resetMsg ? '连接已断开。请刷新，查看草稿处理结果。' : value.error,
    }
  }
  return null
}

function downgradeCreateForSwitch(value: BotCreateState): BotCreateState {
  if ((value.busy || value.uncertain) && value.pendingRequest) {
    const resetMsg = value.busy || value.reconciling || value.reconciled || !value.error
    return {
      ...value,
      busy: false,
      reconciling: false,
      reconciled: false,
      uncertain: true,
      reconciledBot: null,
      error: resetMsg ? '连接已断开。请刷新列表，查看 Bot 是否已创建。' : value.error,
    }
  }
  return emptyCreateState()
}

function downgradeUpdateForSwitch(value: BotUpdateState): BotUpdateState | null {
  if ((value.busy || value.uncertain) && value.pendingRequest) {
    const resetMsg = value.busy || value.reconciling || value.reconciled || !value.error
    return {
      ...value,
      busy: false,
      reconciling: false,
      reconciled: false,
      uncertain: true,
      error: resetMsg ? '连接已断开。请刷新，查看设置是否已保存。' : value.error,
    }
  }
  return null
}

function snapshotPendingForSwitch(
  current: BotsState,
  activeCursors: ReadonlyMap<string, string>,
): NetworkScopedPendingState {
  const composers: Record<string, BotComposerState> = {}
  for (const [botId, composer] of Object.entries(current.composers)) {
    const saved = downgradeComposerForSwitch(composer)
    if (saved) composers[botId] = saved
  }
  const proposalDecisions: Record<string, ProposalDecisionState> = {}
  const proposalPageCursors: Record<string, string> = {}
  for (const [key, entry] of Object.entries(current.proposalDecisions)) {
    const saved = downgradeProposalDecisionForSwitch(entry)
    if (saved) {
      proposalDecisions[key] = saved
      const cursor = activeCursors.get(key)
      if (cursor) proposalPageCursors[key] = cursor
    }
  }
  const updateStateByBot: Record<string, BotUpdateState> = {}
  for (const [botId, entry] of Object.entries(current.updateStateByBot)) {
    const saved = downgradeUpdateForSwitch(entry)
    if (saved) updateStateByBot[botId] = saved
  }
  return {
    composers,
    proposalDecisions,
    createState: downgradeCreateForSwitch(current.createState),
    updateStateByBot,
    proposalPageCursors,
  }
}

function proposalStateRank(state: BotProposalState): number {
  switch (state) {
    case 'pending':
      return 0
    case 'dispatching':
      return 1
    case 'linked':
    case 'dismissed':
      return 2
  }
}

function pageHasTicketReport(messages: readonly BotMessage[], ticketId: string): boolean {
  const reportId = `report-${ticketId}`
  return messages.some((m) => m.message_id === reportId)
}

function proposalNeedsLiveRefresh(proposal: BotProposal, pageMessages: readonly BotMessage[]): boolean {
  if (proposalHasActiveWork(proposal)) return true
  if (
    proposal.state === 'linked' &&
    proposal.ticket &&
    isTicketTerminal(proposal.ticket) &&
    !pageHasTicketReport(pageMessages, proposal.ticket.ticket_id)
  ) {
    return true
  }
  return false
}

function mergeOrderedSlices(
  older: readonly BotMessage[],
  olderSeq: number,
  newer: readonly BotMessage[],
  newerSeq: number,
): { messages: BotMessage[]; tailSeq: number } {
  if (older.length === 0) return { messages: [...newer], tailSeq: newerSeq }
  if (newer.length === 0) return { messages: [...older], tailSeq: olderSeq }
  const newerIds = new Set(newer.map((m) => m.message_id))
  const firstOverlapInOlder = older.findIndex((m) => newerIds.has(m.message_id))
  if (firstOverlapInOlder === -1) {
    return { messages: [...older, ...newer], tailSeq: newerSeq }
  }
  if (newerSeq >= olderSeq) {
    return { messages: [...older.slice(0, firstOverlapInOlder), ...newer], tailSeq: newerSeq }
  }
  const olderIds = new Set(older.map((m) => m.message_id))
  let lastOverlapInNewer = -1
  for (let i = newer.length - 1; i >= 0; i -= 1) {
    if (olderIds.has(newer[i].message_id)) {
      lastOverlapInNewer = i
      break
    }
  }
  const remainder = newer.slice(lastOverlapInNewer + 1)
  return {
    messages: [...older, ...remainder],
    tailSeq: remainder.length > 0 ? newerSeq : olderSeq,
  }
}

const isReport = (message: BotMessage) => message.message_id.startsWith('report-')

/**
 * Core orders reports inside each page. Across loaded pages, carry a report forward past
 * turns that began before its ticket ended. Reports never move earlier than Core placed them.
 */
function orderReports(messages: BotMessage[]): BotMessage[] {
  if (!messages.some(isReport)) return messages
  const out: BotMessage[] = []
  let carried: BotMessage[] = []
  const settle = (until: number) => {
    carried.sort((a, b) => a.created_at_ms - b.created_at_ms)
    const due = carried.filter((m) => m.created_at_ms < until)
    carried = carried.filter((m) => m.created_at_ms >= until)
    out.push(...due)
  }
  for (const message of messages) {
    if (isReport(message)) {
      carried.push(message)
      continue
    }
    if (message.role === 'user' && carried.length > 0) settle(message.created_at_ms)
    out.push(message)
  }
  settle(Infinity)
  return out
}

function assemblePaginationMessages(pagination: BotPaginationState): BotMessage[] {
  const slices: ThreadPageSlice[] = [...pagination.olderPages]
  if (pagination.tail) slices.push(pagination.tail)
  if (slices.length === 0) return []
  let acc: BotMessage[] = [...slices[0].messages]
  let accSeq = slices[0].fetchedSeq
  for (let i = 1; i < slices.length; i += 1) {
    const merged = mergeOrderedSlices(acc, accSeq, slices[i].messages, slices[i].fetchedSeq)
    acc = merged.messages
    accSeq = merged.tailSeq
  }
  const seen = new Set<string>()
  const unique: BotMessage[] = []
  for (const msg of acc) {
    if (!seen.has(msg.message_id)) {
      seen.add(msg.message_id)
      unique.push(msg)
    }
  }
  return orderReports(unique)
}

function applyDecidedProposalGuards(
  messages: readonly BotMessage[],
  decidedProposals: Map<string, BotProposal>,
): { messages: BotMessage[]; replicaLagging: boolean } {
  if (decidedProposals.size === 0) {
    return { messages: [...messages], replicaLagging: false }
  }
  let replicaLagging = false
  const nextMessages = messages.map((msg) => {
    if (msg.proposals.length === 0) return msg
    let changed = false
    const proposals = msg.proposals.map((proposal) => {
      const acked = decidedProposals.get(proposal.proposal_id)
      if (!acked) return proposal
      const incomingRank = proposalStateRank(proposal.state)
      const ackedRank = proposalStateRank(acked.state)
      if (incomingRank < ackedRank) {
        replicaLagging = true
        changed = true
        return acked
      }
      if (proposal.state === 'linked' && acked.state === 'linked' && acked.ticket && !proposal.ticket) {
        replicaLagging = true
        changed = true
        return acked
      }
      if (proposal.state !== 'pending') {
        decidedProposals.delete(proposal.proposal_id)
      }
      return proposal
    })
    return changed ? { ...msg, proposals } : msg
  })
  return { messages: nextMessages, replicaLagging }
}

function sortBotsByActivity(bots: readonly BotProfile[]): BotProfile[] {
  return [...bots].sort((a, b) => b.updated_at_ms - a.updated_at_ms || a.bot_id.localeCompare(b.bot_id))
}

function upsertBotProfile(bots: readonly BotProfile[], profile: BotProfile): BotProfile[] {
  const existing = bots.find((item) => item.bot_id === profile.bot_id)
  if (existing) {
    if (existing.revision_order > profile.revision_order) return [...bots]
    return sortBotsByActivity(bots.map((item) => (item.bot_id === profile.bot_id ? profile : item)))
  }
  return sortBotsByActivity([profile, ...bots])
}

/**
 * Merges a freshly fetched latest thread page and any loaded older pages into thread state
 * without dropping older paginated messages or downgrading newer write-acknowledged
 * proposals/messages when a local replica lags behind a recent write.
 */
function mergeThreadRead(
  existing: BotThreadState | undefined,
  incoming: BotThread,
  pagination: BotPaginationState,
  guards: {
    authoritativeMessageIds: Set<string>
    decidedProposals: Map<string, BotProposal>
    writeProfile: BotProfile | null
  },
): { thread: BotThread; loadedOlder: boolean; replicaLagging: boolean } {
  const prevThread = existing?.thread ?? null
  const loadedOlder = pagination.olderPages.length > 0
  let mergedMessages = assemblePaginationMessages(pagination)
  const mergedMessageIds = new Set(mergedMessages.map((m) => m.message_id))
  const nextBefore = loadedOlder
    ? (pagination.olderPages[0].nextBefore ?? null)
    : (incoming.next_before ?? null)

  // Detect replica lag: a message acknowledged by our own bot_send is not yet visible in bot_get.
  let replicaLagging = false
  for (const ackId of guards.authoritativeMessageIds) {
    if (!mergedMessageIds.has(ackId)) {
      replicaLagging = true
      break
    }
  }
  if (!replicaLagging && guards.writeProfile) {
    if (incoming.bot.revision_order < guards.writeProfile.revision_order) {
      replicaLagging = true
    }
  }

  // If a write-acknowledged message is missing due to replica lag, keep it appended until replica catches up.
  if (replicaLagging && prevThread) {
    for (const msg of prevThread.messages) {
      if (guards.authoritativeMessageIds.has(msg.message_id) && !mergedMessageIds.has(msg.message_id)) {
        mergedMessages.push(msg)
      }
    }
  }

  // Prevent a lagging read from reverting a write-acknowledged non-pending proposal back to pending.
  const proposalGuarded = applyDecidedProposalGuards(mergedMessages, guards.decidedProposals)
  mergedMessages = proposalGuarded.messages
  if (proposalGuarded.replicaLagging) {
    replicaLagging = true
  }

  // Once all acknowledged messages appear in incoming or loaded pages, clear them from the lag set.
  for (const ackId of [...guards.authoritativeMessageIds]) {
    if (mergedMessageIds.has(ackId)) {
      guards.authoritativeMessageIds.delete(ackId)
    }
  }

  // Protect bot profile against a lagging read downgrading an acknowledged write revision.
  let bot = incoming.bot
  if (guards.writeProfile) {
    if (incoming.bot.revision_order >= guards.writeProfile.revision_order) {
      guards.writeProfile = null
    } else {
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
  sendMessage(botId: string, work?: BotSendInput['work'], command?: string): Promise<BotThread | null>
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
  // Isolated per-network pending writes & drafts so disconnect/reconnect or network switches never mix or lose them.
  const pendingByNetwork = new Map<string, NetworkScopedPendingState>()
  const proposalPageCursors = new Map<string, string>()
  // Synchronous single-flight guard tokens preventing double-submit and protecting active guards from stale callbacks.
  let guardToken = 0
  const inFlightSends = new Map<string, number>()
  const inFlightDecisions = new Map<string, number>()
  const inFlightUpdates = new Map<string, number>()
  const inFlightReconciles = new Map<string, number>()
  let createInFlightToken: number | null = null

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
  const paginationByBot = new Map<string, BotPaginationState>()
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
    const prev = state.composers[botId] ?? emptyComposerState()
    const next = updater(prev)
    setState((current) => ({
      ...current,
      composers: { ...current.composers, [botId]: next },
    }))
  }

  function restorePendingForNetwork(networkId: string): NetworkScopedPendingState {
    const saved = pendingByNetwork.get(networkId)
    proposalPageCursors.clear()
    if (!saved) return emptyNetworkScopedPendingState()
    for (const [key, cursor] of Object.entries(saved.proposalPageCursors)) {
      proposalPageCursors.set(key, cursor)
    }
    return {
      composers: { ...saved.composers },
      proposalDecisions: { ...saved.proposalDecisions },
      createState: { ...saved.createState },
      updateStateByBot: { ...saved.updateStateByBot },
      proposalPageCursors: { ...saved.proposalPageCursors },
    }
  }

  function getPagination(botId: string): BotPaginationState {
    let entry = paginationByBot.get(botId)
    if (!entry) {
      entry = { olderPages: [], tail: null }
      paginationByBot.set(botId, entry)
    }
    return entry
  }

  function findOlderPageCursorForProposal(botId: string, proposalId: string): string | null {
    const pagination = paginationByBot.get(botId)
    if (!pagination) return null
    for (let i = pagination.olderPages.length - 1; i >= 0; i -= 1) {
      const page = pagination.olderPages[i]
      if (page.messages.some((m) => m.proposals.some((p) => p.proposal_id === proposalId))) {
        return page.before
      }
    }
    return null
  }

  // Two disjoint windows may have any number of missing turns between them. Keep
  // the new cursor so the user can page back through those turns without a gap.
  function resetDisjointWindow(pagination: BotPaginationState, incoming: BotThread) {
    if (!incoming.next_before || !pagination.tail?.messages.length || !incoming.messages.length) return
    const visible = new Set(incoming.messages.filter((m) => m.role === 'user').map((m) => m.message_id))
    if (visible.size && !pagination.tail.messages.some((m) => m.role === 'user' && visible.has(m.message_id))) {
      pagination.olderPages = []
    }
  }

  function computeSlidOffPage(
    pagination: BotPaginationState | undefined,
    incoming: BotThread,
  ): LoadedOlderPage | null {
    if (!pagination || pagination.olderPages.length === 0 || !pagination.tail || incoming.messages.length === 0) {
      return null
    }
    const nextBefore = incoming.next_before ?? null
    if (!nextBefore || pagination.olderPages.some((p) => p.before === nextBefore)) {
      return null
    }
    const prevTail = pagination.tail.messages
    const incomingIds = new Set(incoming.messages.map((m) => m.message_id))
    const overlapIndex = prevTail.findIndex((m) => m.message_id === incoming.messages[0].message_id)
    if (overlapIndex === 0) return null
    const candidates =
      overlapIndex > 0
        ? prevTail.slice(0, overlapIndex).filter((m) => !incomingIds.has(m.message_id))
        : prevTail.filter((m) => !incomingIds.has(m.message_id))
    const newestOlder = pagination.olderPages[pagination.olderPages.length - 1]
    const newestOlderIds = new Set(newestOlder.messages.map((m) => m.message_id))
    const slid = candidates.filter((m) => !newestOlderIds.has(m.message_id))
    if (slid.length === 0) return null
    // A report placed after a turn that is still in the tail belongs with its proposal.
    const slidReports = new Set(slid.flatMap((m) => m.proposals.map((p) => `report-${p.ticket_id ?? p.ticket?.ticket_id}`)))
    slid.push(...prevTail.filter((m) => slidReports.has(m.message_id) && !slid.includes(m)))
    return {
      before: nextBefore,
      messages: slid,
      nextBefore: pagination.tail.nextBefore,
      fetchedSeq: pagination.tail.fetchedSeq,
    }
  }

  function selectOlderPagesToRefresh(
    botId: string,
    olderPages: readonly LoadedOlderPage[],
    opts: { fromPoll?: boolean; targetProposalId?: string },
  ): string[] {
    if (olderPages.length === 0) return []
    const selected: string[] = []
    const seen = new Set<string>()
    const add = (before: string) => {
      if (seen.has(before)) return
      seen.add(before)
      selected.push(before)
    }

    const proposalPrefix = `${botId}:`
    const uncertainProposalIds = new Set<string>()
    for (const [key, entry] of Object.entries(state.proposalDecisions)) {
      if (key.startsWith(proposalPrefix) && entry.uncertain && entry.pendingRequest) {
        uncertainProposalIds.add(key.slice(proposalPrefix.length))
      }
    }

    // Priority 1: explicitly targeted proposal (e.g. reconcileProposal).
    if (opts.targetProposalId) {
      for (let i = olderPages.length - 1; i >= 0; i -= 1) {
        const page = olderPages[i]
        if (page.messages.some((m) => m.proposals.some((p) => p.proposal_id === opts.targetProposalId))) {
          add(page.before)
        }
      }
    }

    // Priority 2: pages containing uncertain decisions awaiting reconciliation.
    if (uncertainProposalIds.size > 0) {
      for (let i = olderPages.length - 1; i >= 0; i -= 1) {
        const page = olderPages[i]
        if (page.messages.some((m) => m.proposals.some((p) => uncertainProposalIds.has(p.proposal_id)))) {
          add(page.before)
        }
      }
    }

    // A delayed answer can arrive after the user turn has moved to an older page.
    for (const page of olderPages) {
      const ids = new Set(page.messages.map((message) => message.message_id))
      if (page.messages.some((message) =>
        message.role === 'user' && !ids.has('reply-' + message.message_id))) add(page.before)
    }

    // Priority 3: pages containing dispatching, open/unhydrated linked tickets, or terminal tickets awaiting report.
    for (let i = olderPages.length - 1; i >= 0; i -= 1) {
      const page = olderPages[i]
      if (page.messages.some((m) => m.proposals.some((p) => proposalNeedsLiveRefresh(p, page.messages)))) {
        add(page.before)
      }
    }

    // Priority 4: pages containing pending proposals on non-poll refreshes (subscription, foreground, manual refresh).
    if (!opts.fromPoll) {
      for (let i = olderPages.length - 1; i >= 0; i -= 1) {
        const page = olderPages[i]
        if (page.messages.some((m) => m.proposals.some((p) => p.state === 'pending'))) {
          add(page.before)
        }
      }
    }

    return selected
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
      void refreshThreadInternal(activeBotId, { background: true, fromPoll: true, allowMarkNotFound: false })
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
      void refreshAllInternal({ background: true, allowMarkNotFound: false })
    }, subscribeDebounceMs)
  }

  function setTransport(next: BotsTransport | null) {
    if (
      next &&
      transport &&
      next.networkId === transport.networkId &&
      next.nodeId === transport.nodeId &&
      next.generation === transport.generation &&
      next.rpc === transport.rpc &&
      next.isCurrent()
    ) {
      return
    }
    // Snapshot & downgrade all pending/in-flight writes for the departing network before resetting state.
    if (state.networkId !== null) {
      pendingByNetwork.set(state.networkId, snapshotPendingForSwitch(state, proposalPageCursors))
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
    createInFlightToken = null

    if (!next) {
      paginationByBot.clear()
      proposalPageCursors.clear()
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
    const restored = restorePendingForNetwork(next.networkId)
    if (networkChanged) {
      paginationByBot.clear()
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
        composers: restored.composers,
        proposalDecisions: restored.proposalDecisions,
        createState: restored.createState,
        updateStateByBot: restored.updateStateByBot,
      }))
    } else {
      setState((prev) => ({
        ...prev,
        connected: true,
        composers: restored.composers,
        proposalDecisions: restored.proposalDecisions,
        createState: restored.createState,
        updateStateByBot: restored.updateStateByBot,
      }))
    }

    const epoch = sessionEpoch
    unsubscribeTransport = next.subscribe((event: ChangedEvent) => {
      if (!isActiveSession(epoch, next)) return
      if (event.type === 'resync' || event.type === 'invalidate' || event.type === 'records' || event.type === 'session_digest') {
        scheduleSubscribedRefresh()
      }
    })

    void refreshAllInternal({ background: !networkChanged, allowMarkNotFound: false })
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
    refreshedProposalIds: ReadonlySet<string>,
    extraRefreshedProposals?: ReadonlyMap<string, BotProposal>,
  ) {
    if (replicaLagging) return

    // 1. Reconcile uncertain bot_send.
    const composer = state.composers[botId]
    if (composer?.uncertain && composer.pendingRequest) {
      const received = thread.messages.some(
        (message) => message.role === 'user' && message.call_ref === composer.pendingRequest?.call_ref,
      )
      if (received) {
        updateComposer(botId, settledComposer)
      } else if (allowMarkNotFound) {
        if (composer.acceptingNode && transport && composer.acceptingNode !== transport.nodeId) {
          updateComposer(botId, (prev) => ({
            ...prev,
            reconciled: false,
            reconciling: false,
            error: '原设备还没有同步这条消息。请连接原设备检查发送状态，再决定是否重试。',
          }))
        } else {
          updateComposer(botId, (prev) => ({
            ...prev,
            reconciled: true,
            reconciling: false,
            error: '暂时没看到这条消息，可以重试发送。',
          }))
        }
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

    // 3. Reconcile uncertain bot_decide proposals for this bot against fresh read data and call_ref/decision.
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
      const latest = extraRefreshedProposals?.get(proposalId) ?? proposalById.get(proposalId)
      if (!latest) continue
      const pending = entry.pendingRequest
      if (latest.state !== 'pending') {
        const matchesOperation =
          (pending.decision === 'dismiss' && latest.state === 'dismissed') ||
          (pending.decision === 'dispatch' && (latest.state === 'dispatching' || latest.state === 'linked'))
        const refMatches = latest.decision_ref === pending.call_ref
        proposalPageCursors.delete(key)
        updates[key] =
          matchesOperation && refMatches
            ? emptyProposalDecisionState()
            : {
                ...emptyProposalDecisionState(),
                error: '这项任务提议已由其他设备处理，请查看最新状态。',
              }
        hasProposalUpdates = true
      } else if (allowMarkNotFound && refreshedProposalIds.has(proposalId)) {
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
    if (!active || !active.isCurrent()) return false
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

  async function refreshBotsInternal(opts: { background?: boolean; allowMarkNotFound: boolean }): Promise<boolean> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !active.isCurrent()) return false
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
          } else if (serverItem.revision_order >= writeProfile.revision_order) {
            botWriteProfiles.delete(botId)
          } else {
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
        reconcileCreateFromBots(merged, opts.allowMarkNotFound)
      }

      if (nextSelected && !state.threads[nextSelected]?.thread && !state.threads[nextSelected]?.loading) {
        void refreshThreadInternal(nextSelected, { background: false, allowMarkNotFound: false })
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

  async function refreshBots(opts: { background?: boolean } = {}): Promise<boolean> {
    return refreshBotsInternal({ background: opts.background, allowMarkNotFound: !opts.background })
  }

  async function refreshThreadInternal(
    botId: string,
    opts: { background?: boolean; allowMarkNotFound: boolean; fromPoll?: boolean; targetProposalId?: string },
  ): Promise<boolean> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !active.isCurrent() || !botId) return false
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

      const currentPagination = paginationByBot.get(botId)
      const slidPage = computeSlidOffPage(currentPagination, incoming)
      const candidateOlderPages: LoadedOlderPage[] = currentPagination
        ? slidPage
          ? [...currentPagination.olderPages, slidPage]
          : currentPagination.olderPages
        : []

      const cursorsToRefresh = selectOlderPagesToRefresh(botId, candidateOlderPages, {
        fromPoll: opts.fromPoll,
        targetProposalId: opts.targetProposalId,
      })

      const fetchedOlderByCursor = new Map<string, BotThread>()
      // Bound parallel reads, not the set of visible pages that can receive an update.
      for (let start = 0; start < cursorsToRefresh.length; start += MAX_OLDER_PAGES_PER_REFRESH) {
        const batch = cursorsToRefresh.slice(start, start + MAX_OLDER_PAGES_PER_REFRESH)
        const fetched = await Promise.all(
          batch.map(async (before) => {
            const pageThread = await getBot(active.rpc, botId, { before, limit: pageSize })
            return [before, pageThread] as const
          }),
        )
        if (!isActiveSession(epoch, active) || reqSeq < (latestThreadAppliedSeq.get(botId) ?? 0)) return false
        for (const [before, pageThread] of fetched) {
          fetchedOlderByCursor.set(before, pageThread)
        }
      }

      const refreshedProposalIds = new Set<string>()
      for (const message of incoming.messages) {
        for (const proposal of message.proposals) {
          refreshedProposalIds.add(proposal.proposal_id)
        }
      }
      for (const pageThread of fetchedOlderByCursor.values()) {
        for (const message of pageThread.messages) {
          for (const proposal of message.proposals) {
            refreshedProposalIds.add(proposal.proposal_id)
          }
        }
      }

      // If reconciling a specific proposal not present in tail or loaded older pages (e.g. after disconnect cleared threads),
      // probe its recorded cursor hint or boundedly walk next_before to read its authoritative server state.
      const extraRefreshedProposals = new Map<string, BotProposal>()
      if (opts.targetProposalId && !refreshedProposalIds.has(opts.targetProposalId)) {
        const targetId = opts.targetProposalId
        const triedCursors = new Set<string>(fetchedOlderByCursor.keys())
        const nextBeforeByCursor = new Map<string, string | null>()
        for (const [cursor, pageThread] of fetchedOlderByCursor.entries()) {
          nextBeforeByCursor.set(cursor, pageThread.next_before ?? null)
        }
        const findInMessages = (messages: readonly BotMessage[]): BotProposal | null => {
          for (const message of messages) {
            for (const proposal of message.proposals) {
              if (proposal.proposal_id === targetId) return proposal
            }
          }
          return null
        }

        const hintCursor = proposalPageCursors.get(decisionKey(botId, targetId))
        if (hintCursor && !triedCursors.has(hintCursor)) {
          triedCursors.add(hintCursor)
          const hintPage = await getBot(active.rpc, botId, { before: hintCursor, limit: pageSize })
          if (!isActiveSession(epoch, active)) return false
          nextBeforeByCursor.set(hintCursor, hintPage.next_before ?? null)
          const found = findInMessages(hintPage.messages)
          if (found) {
            extraRefreshedProposals.set(targetId, found)
            refreshedProposalIds.add(targetId)
          }
        }

        if (!refreshedProposalIds.has(targetId)) {
          let cursor = incoming.next_before ?? null
          let walks = 0
          while (cursor && walks < MAX_RECONCILE_PAGE_WALKS) {
            if (triedCursors.has(cursor)) {
              cursor = nextBeforeByCursor.get(cursor) ?? null
              continue
            }
            triedCursors.add(cursor)
            walks += 1
            const walkPage = await getBot(active.rpc, botId, { before: cursor, limit: pageSize })
            if (!isActiveSession(epoch, active)) return false
            nextBeforeByCursor.set(cursor, walkPage.next_before ?? null)
            const found = findInMessages(walkPage.messages)
            if (found) {
              extraRefreshedProposals.set(targetId, found)
              refreshedProposalIds.add(targetId)
              break
            }
            cursor = walkPage.next_before ?? null
          }
        }
      }

      // Re-verify staleness after all async fetches complete so newer writes are never overwritten.
      const appliedAfter = latestThreadAppliedSeq.get(botId) ?? 0
      const writeSeqAfter = botWriteSeq.get(botId) ?? 0
      if (reqSeq < appliedAfter || reqSeq < writeSeqAfter) return false
      latestThreadAppliedSeq.set(botId, reqSeq)

      const pagination = getPagination(botId)
      resetDisjointWindow(pagination, incoming)
      const latestSlid = computeSlidOffPage(pagination, incoming)
      if (latestSlid) {
        pagination.olderPages.push(latestSlid)
      }
      if (fetchedOlderByCursor.size > 0) {
        pagination.olderPages = pagination.olderPages.map((page) => {
          const fresh = fetchedOlderByCursor.get(page.before)
          if (!fresh) return page
          return {
            before: page.before,
            messages: fresh.messages,
            nextBefore: fresh.next_before ?? null,
            fetchedSeq: reqSeq,
          }
        })
      }
      pagination.tail = {
        messages: incoming.messages,
        nextBefore: incoming.next_before ?? null,
        fetchedSeq: reqSeq,
      }

      const { ackSet, decided } = guardsForBot(botId)
      const writeProfile = botWriteProfiles.get(botId) ?? null
      const merged = mergeThreadRead(state.threads[botId], incoming, pagination, {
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

      reconcileThreadOperations(
        botId,
        merged.thread,
        merged.replicaLagging,
        opts.allowMarkNotFound,
        refreshedProposalIds,
        extraRefreshedProposals,
      )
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

  async function refreshThread(botId: string, opts: { background?: boolean } = {}): Promise<boolean> {
    return refreshThreadInternal(botId, { background: opts.background, allowMarkNotFound: !opts.background })
  }

  async function refreshAllInternal(opts: { background?: boolean; allowMarkNotFound: boolean }): Promise<void> {
    const activeBot = state.selectedBotId
    await Promise.all([
      refreshNodes(),
      refreshBotsInternal(opts),
      activeBot ? refreshThreadInternal(activeBot, opts) : Promise.resolve(),
    ])
  }

  async function refreshAll(opts: { background?: boolean } = {}): Promise<void> {
    await refreshAllInternal({ background: opts.background, allowMarkNotFound: !opts.background })
  }

  async function selectBot(botId: string | null): Promise<void> {
    pollTicks = 0
    setState((prev) => ({ ...prev, selectedBotId: botId }))
    if (botId && transport && transport.isCurrent()) {
      await refreshThreadInternal(botId, {
        background: Boolean(state.threads[botId]?.thread),
        allowMarkNotFound: false,
      })
    }
  }

  async function loadOlderMessages(botId: string): Promise<void> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !active.isCurrent()) return
    const current = state.threads[botId]
    const before = current?.thread?.next_before
    if (!current?.thread || !before || current.loadingOlder) return
    const reqSeq = ++seq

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
        const pagination = getPagination(botId)
        if (!pagination.tail) {
          pagination.tail = {
            messages: entry.thread.messages,
            nextBefore: entry.thread.next_before ?? null,
            fetchedSeq: latestThreadAppliedSeq.get(botId) ?? 0,
          }
        }
        if (!pagination.olderPages.some((p) => p.before === before)) {
          pagination.olderPages.unshift({
            before,
            messages: older.messages,
            nextBefore: older.next_before ?? null,
            fetchedSeq: reqSeq,
          })
        }
        const { decided } = guardsForBot(botId)
        const assembled = applyDecidedProposalGuards(assemblePaginationMessages(pagination), decided)
        return {
          ...prev,
          threads: {
            ...prev.threads,
            [botId]: {
              ...entry,
              loadingOlder: false,
              olderError: null,
              loadedOlder: true,
              replicaLagging: entry.replicaLagging || assembled.replicaLagging,
              thread: {
                ...entry.thread,
                messages: assembled.messages,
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
    if (!active || !active.isCurrent() || !current.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.sending || current.reconciling) return 'failed'

    const token = ++guardToken
    inFlightReconciles.set(guardKey, token)
    updateComposer(botId, (prev) => ({ ...prev, reconciling: true }))
    try {
      const ok = await refreshThreadInternal(botId, { background: false, allowMarkNotFound: true })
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
      releaseGuard(inFlightReconciles, guardKey, token)
      if (isActiveSession(epoch, active)) {
        const latest = getComposer(botId)
        if (latest.reconciling) {
          updateComposer(botId, (prev) => ({ ...prev, reconciling: false }))
        }
      }
    }
  }

  function applyAuthoritativeThreadWrite(botId: string, returned: BotThread, writeSeq: number, sentRef?: string) {
    const { ackSet, decided } = guardsForBot(botId)
    for (const msg of returned.messages) {
      // Only the submitted turn is acknowledged by this call. Other messages can
      // legitimately slide out of a smaller read page and must not move to its end.
      if (sentRef && msg.role === 'user' && (msg.call_ref === sentRef ||
          (!msg.call_ref && msg.message_id === returned.pending))) ackSet.add(msg.message_id)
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

    const pagination = getPagination(botId)
    resetDisjointWindow(pagination, returned)
    const slid = computeSlidOffPage(pagination, returned)
    if (slid) {
      pagination.olderPages.push(slid)
    }
    pagination.tail = {
      messages: returned.messages,
      nextBefore: returned.next_before ?? null,
      fetchedSeq: writeSeq,
    }

    const existing = state.threads[botId]
    // Preserve older paginated history without clearing replica-lag guards (those clear only when bot_get confirms).
    const merged = mergeThreadRead(existing, returned, pagination, {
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

  async function sendMessage(botId: string, work?: BotSendInput['work'], command?: string): Promise<BotThread | null> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !active.isCurrent()) {
      updateComposer(botId, (prev) => ({ ...prev, error: '当前离线，连上设备后再发送。' }))
      return null
    }
    const current = getComposer(botId)
    if (inFlightSends.has(botId) || current.sending || current.reconciling) return null
    // Only the composer's explicit retry may replay an uncertain send.
    if (command && current.uncertain) return null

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
      const content = (command ?? current.text).trim()
      if (!content) return null
      request = {
        bot_id: botId,
        content,
        call_ref: nextCallRef(),
        intent: command ? 'chat' : current.intent,
        ...(work ? { work: { ...work } } : {}),
      }
    }

    const token = ++guardToken
    inFlightSends.set(botId, token)
    updateComposer(botId, (prev) => ({
      ...prev,
      sending: true,
      error: null,
      reconciled: false,
      reconciling: false,
      acceptingNode: prev.uncertain && prev.acceptingNode ? prev.acceptingNode : active.nodeId,
      pendingCallRef: request.call_ref,
      pendingRequest: request,
      keepDraft: prev.uncertain ? prev.keepDraft : Boolean(command),
    }))

    try {
      const returned = await sendBotMessage(active.rpc, request)
      if (!isActiveSession(epoch, active)) return null
      const writeSeq = ++seq
      pollTicks = 0
      applyAuthoritativeThreadWrite(botId, returned, writeSeq, request.call_ref)
      updateComposer(botId, settledComposer)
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
        acceptingNode: uncertain ? (prev.acceptingNode ?? active.nodeId) : null,
        pendingCallRef: uncertain ? request.call_ref : null,
        pendingRequest: uncertain ? request : null,
      }))
      return null
    } finally {
      releaseGuard(inFlightSends, botId, token)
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
    if (!active || !active.isCurrent()) {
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

    const olderPageCursor = findOlderPageCursorForProposal(botId, proposalId)
    if (olderPageCursor) {
      proposalPageCursors.set(key, olderPageCursor)
    }

    const token = ++guardToken
    inFlightDecisions.set(key, token)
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
      proposalPageCursors.delete(key)
      setState((prev) => ({
        ...prev,
        proposalDecisions: {
          ...prev.proposalDecisions,
          [key]: emptyProposalDecisionState(),
        },
      }))

      // bot_decide returns only the latest tail page. If the decided proposal lives on an older loaded page,
      // refresh that older page immediately so card state and any terminal report update right away.
      const proposalInReturned = returned.messages.some((m) =>
        m.proposals.some((p) => p.proposal_id === proposalId),
      )
      const refreshCursor = !proposalInReturned
        ? (findOlderPageCursorForProposal(botId, proposalId) ?? olderPageCursor)
        : null
      if (refreshCursor) {
        try {
          const olderFresh = await getBot(active.rpc, botId, { before: refreshCursor, limit: pageSize })
          if (isActiveSession(epoch, active) && (botWriteSeq.get(botId) ?? 0) <= writeSeq) {
            const pagination = paginationByBot.get(botId)
            if (pagination) {
              const { decided } = guardsForBot(botId)
              for (const msg of olderFresh.messages) {
                for (const proposal of msg.proposals) {
                  if (proposal.proposal_id === proposalId && proposal.state !== 'pending') {
                    decided.set(proposal.proposal_id, proposal)
                  }
                }
              }
              let matchedPage = false
              pagination.olderPages = pagination.olderPages.map((page) => {
                if (page.before !== refreshCursor) return page
                matchedPage = true
                return {
                  before: page.before,
                  messages: olderFresh.messages,
                  nextBefore: olderFresh.next_before ?? null,
                  fetchedSeq: writeSeq,
                }
              })
              if (matchedPage) {
                const currentThread = state.threads[botId]?.thread ?? returned
                const assembled = applyDecidedProposalGuards(
                  assemblePaginationMessages(pagination),
                  new Map(decided),
                )
                const updatedThread: BotThread = {
                  ...currentThread,
                  bot: olderFresh.bot.revision_order >= currentThread.bot.revision_order ? olderFresh.bot : currentThread.bot,
                  messages: assembled.messages,
                  next_before: pagination.olderPages[0]?.nextBefore ?? currentThread.next_before ?? null,
                }
                setState((prev) => {
                  const existing = prev.threads[botId]
                  if (!existing) return prev
                  return {
                    ...prev,
                    bots: upsertBotProfile(prev.bots, updatedThread.bot),
                    threads: {
                      ...prev.threads,
                      [botId]: {
                        ...existing,
                        thread: updatedThread,
                        loadedOlder: pagination.olderPages.length > 0,
                      },
                    },
                  }
                })
                return updatedThread
              }
            }
          }
        } catch {
          // Decision already succeeded on the server; leave recovery to subsequent refresh/polling.
        }
      }

      return state.threads[botId]?.thread ?? returned
    } catch (error) {
      if (!isActiveSession(epoch, active)) return null
      const uncertain = isUncertainWriteError(error)
      if (!uncertain) {
        proposalPageCursors.delete(key)
      }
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
              : request.decision === 'dispatch' ? ticketRejectionMessage(error) : botErrorMessage(error, '忽略提议'),
            uncertain,
            reconciled: false,
            reconciling: false,
          },
        },
      }))
      return null
    } finally {
      releaseGuard(inFlightDecisions, key, token)
    }
  }

  async function reconcileProposal(botId: string, proposalId: string): Promise<'applied' | 'not_found' | 'failed'> {
    const active = transport
    const epoch = sessionEpoch
    const key = decisionKey(botId, proposalId)
    const guardKey = `proposal:${key}`
    const current = state.proposalDecisions[key]
    if (!active || !active.isCurrent() || !current?.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return 'failed'

    const token = ++guardToken
    inFlightReconciles.set(guardKey, token)
    setState((prev) => ({
      ...prev,
      proposalDecisions: {
        ...prev.proposalDecisions,
        [key]: { ...prev.proposalDecisions[key], reconciling: true },
      },
    }))
    try {
      const ok = await refreshThreadInternal(botId, {
        background: false,
        allowMarkNotFound: true,
        targetProposalId: proposalId,
      })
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
      if (!after?.uncertain) return after?.error ? 'failed' : 'applied'
      return after.reconciled ? 'not_found' : 'failed'
    } finally {
      releaseGuard(inFlightReconciles, guardKey, token)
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
      if (!existing || existing.busy || existing.uncertain || existing.reconciling) return prev
      return {
        ...prev,
        proposalDecisions: { ...prev.proposalDecisions, [key]: emptyProposalDecisionState() },
      }
    })
  }

  async function createBotAction(input: Omit<BotCreateInput, 'call_ref'>): Promise<BotProfile | null> {
    const active = transport
    const epoch = sessionEpoch
    if (!active || !active.isCurrent()) {
      setState((prev) => ({ ...prev, createState: { ...prev.createState, error: '当前离线，连上设备后再创建。' } }))
      return null
    }
    const current = state.createState
    if (createInFlightToken !== null || current.busy || current.reconciling) return null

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

    const token = ++guardToken
    createInFlightToken = token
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
      void refreshThreadInternal(profile.bot_id, { background: false, allowMarkNotFound: false })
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
      if (createInFlightToken === token) {
        createInFlightToken = null
      }
    }
  }

  async function reconcileCreate(): Promise<
    { outcome: 'applied'; bot: BotProfile } | { outcome: 'not_found' } | { outcome: 'failed' }
  > {
    const active = transport
    const epoch = sessionEpoch
    const guardKey = 'create'
    const current = state.createState
    if (!active || !active.isCurrent() || !current.uncertain || !current.pendingRequest) return { outcome: 'failed' }
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return { outcome: 'failed' }

    const token = ++guardToken
    inFlightReconciles.set(guardKey, token)
    setState((prev) => ({
      ...prev,
      createState: { ...prev.createState, reconciling: true },
    }))
    try {
      const ok = await refreshBotsInternal({ background: false, allowMarkNotFound: true })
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
      releaseGuard(inFlightReconciles, guardKey, token)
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
      if (prev.createState.busy || prev.createState.uncertain || prev.createState.reconciling) return prev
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
    if (!active || !active.isCurrent()) {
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

    const token = ++guardToken
    inFlightUpdates.set(botId, token)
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
      releaseGuard(inFlightUpdates, botId, token)
    }
  }

  async function reconcileUpdate(botId: string): Promise<'applied' | 'conflict' | 'not_found' | 'failed'> {
    const active = transport
    const epoch = sessionEpoch
    const guardKey = `update:${botId}`
    const current = state.updateStateByBot[botId]
    if (!active || !active.isCurrent() || !current?.uncertain || !current.pendingRequest) return 'failed'
    if (inFlightReconciles.has(guardKey) || current.busy || current.reconciling) return 'failed'

    const token = ++guardToken
    inFlightReconciles.set(guardKey, token)
    setState((prev) => ({
      ...prev,
      updateStateByBot: {
        ...prev.updateStateByBot,
        [botId]: { ...prev.updateStateByBot[botId], reconciling: true },
      },
    }))
    try {
      const ok = await refreshThreadInternal(botId, { background: false, allowMarkNotFound: true })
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
      releaseGuard(inFlightReconciles, guardKey, token)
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
      if (!existing || existing.busy || existing.uncertain || existing.reconciling) return prev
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
    if (!transport || !transport.isCurrent() || !state.connected) return
    pollTicks = 0
    void refreshAllInternal({ background: true, allowMarkNotFound: false })
  }

  function dispose() {
    unsubscribeTransport?.()
    unsubscribeTransport = null
    clearTimers()
    sessionEpoch += 1
    transport = null
    paginationByBot.clear()
    pendingByNetwork.clear()
    proposalPageCursors.clear()
    inFlightSends.clear()
    inFlightDecisions.clear()
    inFlightUpdates.clear()
    inFlightReconciles.clear()
    createInFlightToken = null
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
