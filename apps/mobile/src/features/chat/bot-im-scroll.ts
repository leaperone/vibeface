import type { BotMessage } from '@vibeface/client/bots.ts'

const NEAR_BOTTOM = 64
type Message = Pick<BotMessage, 'message_id' | 'created_at_ms'> & Partial<Pick<BotMessage, 'role' | 'call_ref'>>
type Row = { y: number; height: number }
type Anchor = { kind: 'message'; messageId: string; offsetInViewport: number } | { kind: 'offset'; y: number }
type Destination = { kind: 'latest' } | Anchor
type Metrics = { offsetY: number; contentHeight: number; layoutHeight: number }

export interface BotScrollState extends Metrics {
  scopeKey: string | null
  hidden: boolean
  positioned: boolean
  hasContent: boolean
  mode: 'following' | 'reading' | 'jumping'
  userDragging: boolean
  userScrolling: boolean
  headId: string | null
  tail: Message | undefined
  unreadCount: number
  orderedMessageIds: string[]
  awaitingPageSize: boolean
  rows: Map<string, Row>
  target: Destination | null
  pendingJump: { messageId: string; offsetInViewport: number; animated: boolean } | null
  returnAnchor: Anchor | null
  prependAnchor: { anchorMessageId: string; anchorOffsetInViewport: number; oldY: number; headId: string | null } | null
}

export type ScrollTransition = {
  state: BotScrollState
  command: { type: 'scrollToEnd'; animated: boolean } | { type: 'scrollTo'; y: number; animated: boolean } | null
  highlightMessageId?: string
}

export function createBotScrollState(scopeKey: string | null): BotScrollState {
  return {
    scopeKey, hidden: false, positioned: false, hasContent: false, mode: 'following',
    userDragging: false, userScrolling: false, offsetY: 0, contentHeight: 0, layoutHeight: 0,
    headId: null, tail: undefined, unreadCount: 0, orderedMessageIds: [], awaitingPageSize: false, rows: new Map(),
    target: null, pendingJump: null, returnAnchor: null, prependAnchor: null,
  }
}

export function setScrollHidden(state: BotScrollState, hidden: boolean): BotScrollState {
  if (!hidden) return { ...state, hidden }
  return { ...state, hidden, target: null, pendingJump: null, prependAnchor: null,
    userDragging: false, userScrolling: false, mode: follows(state) ? 'following' : 'reading' }
}

function follows(s: BotScrollState) {
  return s.mode === 'following' || s.target?.kind === 'latest'
}

function near(s: Metrics) {
  return s.contentHeight - s.offsetY - s.layoutHeight <= NEAR_BOTTOM
}

export function capture(s: BotScrollState): Anchor {
  for (const id of s.orderedMessageIds) {
    const row = s.rows.get(id)
    if (row && row.y + row.height > s.offsetY + 8) {
      return { kind: 'message', messageId: id, offsetInViewport: row.y - s.offsetY }
    }
  }
  return { kind: 'offset', y: Math.max(0, s.offsetY) }
}

function follow(state: BotScrollState, animated = false): ScrollTransition {
  const scroll = state.positioned && !state.hidden && !state.userDragging && !state.prependAnchor && follows(state)
  return { state, command: scroll ? { type: 'scrollToEnd', animated } : null }
}

export function applyMessagesChanged(s: BotScrollState, input: {
  messages: readonly Message[]; hasThread: boolean; animated?: boolean
}): ScrollTransition {
  const { messages, hasThread, animated = true } = input
  const ids = messages.map(m => m.message_id)
  const tail = messages.findLast(m => !m.message_id.startsWith('sending-'))
  if (s.headId !== ids[0] || s.orderedMessageIds.length > ids.length || s.tail?.message_id !== tail?.message_id) {
    const visible = new Set(ids)
    for (const id of s.rows.keys()) if (!visible.has(id)) s.rows.delete(id)
  }

  let added = 0
  if (s.positioned && tail && s.tail && tail.message_id !== s.tail.message_id) {
    const old = s.tail
    // Phone turns receive new IDs on import. The user's call_ref still identifies the pair.
    const index = ids.lastIndexOf(old.message_id)
    const imported = old.message_id.startsWith('reply-phone-')
      ? messages.find(m => m.role === 'user' && m.call_ref === old.message_id.slice(6)) : undefined
    const previous = imported ? ids.indexOf('reply-' + imported.message_id) : index
    const end = ids.lastIndexOf(tail.message_id)
    added = previous >= 0 ? Math.max(0, end - previous)
      : messages.slice(0, end + 1).filter(m => m.created_at_ms > old.created_at_ms).length
  }

  const state = {
    ...s, orderedMessageIds: ids, headId: ids[0] ?? null, hasContent: hasThread || ids.length > 0, tail,
    awaitingPageSize: s.awaitingPageSize || (s.headId !== null && ids[0] !== s.headId && ids.includes(s.headId)),
    unreadCount: follows(s) ? 0 : s.unreadCount + added,
  }
  if (!s.positioned && state.hasContent && s.contentHeight > 0) return applyContentSizeChange(state, s.contentHeight)
  return added ? follow(state, animated) : { state, command: null }
}

export function applyContentSizeChange(s: BotScrollState, contentHeight: number): ScrollTransition {
  if (s.hidden || contentHeight <= 0) return { state: s, command: null }
  const state = { ...s, contentHeight, awaitingPageSize: false, positioned: Boolean(s.scopeKey && s.hasContent) }
  if (s.pendingJump && s.rows.has(s.pendingJump.messageId)) {
    const { messageId, offsetInViewport, animated } = s.pendingJump
    return jump(state, { kind: 'message', messageId, offsetInViewport }, animated, false)
  }
  return follow(state)
}

export function applyLayoutChange(s: BotScrollState, layoutHeight: number): ScrollTransition {
  if (s.hidden || layoutHeight <= 0 || layoutHeight === s.layoutHeight) return { state: s, command: null }
  return follow({ ...s, layoutHeight })
}

export function applyRowLayout(s: BotScrollState, messageId: string, row: Row): ScrollTransition {
  if (s.hidden || row.height <= 0) return { state: s, command: null }
  // The viewport owns one measurement cache. Copying it per row makes each prepend quadratic.
  s.rows.set(messageId, row)
  if (s.pendingJump?.messageId === messageId) {
    const { offsetInViewport, animated } = s.pendingJump
    return jump(s, { kind: 'message', messageId, offsetInViewport }, animated, false)
  }
  const anchor = s.prependAnchor
  if (anchor?.anchorMessageId === messageId && s.headId !== anchor.headId && row.y !== anchor.oldY) {
    const y = Math.max(0, row.y - anchor.anchorOffsetInViewport)
    // Row layout can arrive before the new content height. Never infer proximity using the old height.
    return { state: { ...s, offsetY: y, prependAnchor: null, mode: 'reading' },
      command: { type: 'scrollTo', y, animated: false } }
  }
  return { state: s, command: null }
}

export function applyBeginDrag(s: BotScrollState): BotScrollState {
  return { ...s, userDragging: true, userScrolling: true, target: null, pendingJump: null,
    mode: s.mode === 'jumping' ? 'reading' : s.mode, returnAnchor: s.mode === 'following' ? null : s.returnAnchor }
}

export function applyEndDrag(s: BotScrollState, metrics?: Metrics): BotScrollState {
  const state = { ...s, userDragging: false }
  if (!metrics || s.hidden) return state
  if (s.mode === 'following' && !near(metrics)) {
    return { ...state, ...metrics, mode: 'reading' }
  }
  return applyScrollPosition(state, metrics)
}

export function applyScrollToTop(s: BotScrollState): BotScrollState {
  if (s.hidden) return s
  return { ...s, mode: 'reading', offsetY: 0, userDragging: false, userScrolling: false,
    target: null, pendingJump: null, prependAnchor: null }
}

export function applyMomentumEnd(s: BotScrollState): BotScrollState {
  if (s.pendingJump || (!s.userScrolling && !s.target)) return s
  const bottom = s.target?.kind === 'latest' || near(s)
  return { ...s, mode: bottom ? 'following' : 'reading', target: null,
    userScrolling: false, userDragging: false, unreadCount: bottom ? 0 : s.unreadCount }
}

export function applyScrollPosition(s: BotScrollState, metrics: Metrics): BotScrollState {
  if (s.hidden) return s
  const state = { ...s, ...metrics }
  if (s.prependAnchor && s.prependAnchor.headId === s.headId && s.offsetY !== state.offsetY) {
    state.prependAnchor = applyBeginPrepend(state).prependAnchor
  }
  if (s.pendingJump) return state
  if (s.target) {
    const y = destinationY(state, s.target)
    if (y === undefined || Math.abs(state.offsetY - y) > 2) return state
    return applyMomentumEnd(state)
  }
  const movedUp = state.offsetY < s.offsetY - 1
  if (s.userScrolling && (s.userDragging || movedUp) && !near(state)) return { ...state, mode: 'reading' }
  if (near(state) && !s.prependAnchor) return { ...state, mode: 'following', unreadCount: 0 }
  return state
}

function destinationY(s: BotScrollState, target: Destination) {
  const end = Math.max(0, s.contentHeight - s.layoutHeight)
  if (target.kind === 'latest') return end
  if (target.kind === 'offset') return target.y
  const row = s.rows.get(target.messageId)
  // A prepended row can be measured before the ScrollView reports the enlarged content.
  if (!row || s.awaitingPageSize || row.y + row.height > s.contentHeight + 1) return
  return Math.min(end, Math.max(0, row.y - target.offsetInViewport))
}

function jump(s: BotScrollState, target: Destination, animated: boolean, recordReturn: boolean): ScrollTransition {
  if (s.hidden) return { state: s, command: null }
  const latest = target.kind === 'latest'
  const state: BotScrollState = {
    ...s, userDragging: false, userScrolling: false, prependAnchor: null, pendingJump: null, target: null,
    mode: 'jumping', unreadCount: latest ? 0 : s.unreadCount,
    returnAnchor: recordReturn && s.mode === 'reading' ? capture(s) : s.returnAnchor,
  }
  const y = destinationY(s, target)
  if (y === undefined) {
    if (target.kind === 'message') state.pendingJump = { ...target, animated }
    return { state, command: null }
  }
  if (animated && Math.abs(y - s.offsetY) > 1) state.target = target
  else {
    state.offsetY = y
    state.mode = latest || near(state) ? 'following' : 'reading'
    if (state.mode === 'following') state.unreadCount = 0
  }
  return {
    state, command: latest ? { type: 'scrollToEnd', animated } : { type: 'scrollTo', y, animated },
    highlightMessageId: target.kind === 'message' ? target.messageId : undefined,
  }
}

type JumpOptions = { animated?: boolean; recordReturn?: boolean }
export function applySendInitiated(s: BotScrollState, { animated = true }: JumpOptions = {}): ScrollTransition {
  return follow({ ...s, mode: 'following', pendingJump: null, target: null, returnAnchor: null,
    prependAnchor: null, userScrolling: false, userDragging: false, unreadCount: 0 }, animated)
}

export function applyJumpToLatest(s: BotScrollState, options: JumpOptions = {}) {
  return jump(s, { kind: 'latest' }, options.animated ?? true, options.recordReturn ?? true)
}

export function applyJumpToTop(s: BotScrollState, options: JumpOptions = {}) {
  return jump(s, { kind: 'offset', y: 0 }, options.animated ?? true, options.recordReturn ?? true)
}

export function applyJumpToMessage(s: BotScrollState, options: JumpOptions & { messageId: string }) {
  return jump(s, { kind: 'message', messageId: options.messageId, offsetInViewport: 24 },
    options.animated ?? true, options.recordReturn ?? true)
}

export function applyReturnToPrior(s: BotScrollState, { animated = true }: JumpOptions = {}): ScrollTransition {
  const target = s.returnAnchor
  if (!target || s.hidden) return { state: s, command: null }
  const state = { ...s, returnAnchor: null }
  if (target.kind === 'message' && !s.rows.has(target.messageId)) return { state, command: null }
  return jump(state, target, animated, false)
}

export function applyBeginPrepend(s: BotScrollState): BotScrollState {
  const anchor = capture(s)
  if (anchor.kind !== 'message') return s
  return { ...s, target: null, prependAnchor: {
    anchorMessageId: anchor.messageId, anchorOffsetInViewport: anchor.offsetInViewport,
    oldY: s.offsetY + anchor.offsetInViewport, headId: s.headId,
  } }
}

export function applyCancelPrepend(s: BotScrollState) {
  return { ...s, prependAnchor: null }
}

export function selectScrollControls(s: BotScrollState) {
  const hasMessages = s.orderedMessageIds.length > 0
  const showJumpLatest = hasMessages && !follows(s) && (!near(s) || s.unreadCount > 0)
  return {
    showJumpTop: hasMessages && s.contentHeight - s.layoutHeight > 240 && s.offsetY > 200,
    showJumpLatest, unreadCount: showJumpLatest ? s.unreadCount : 0,
    showReturnPrior: hasMessages && !!s.returnAnchor,
  }
}

export function shouldAutoLoadOlder(s: BotScrollState, options: {
  hasNextBefore: boolean; loadingOlder: boolean; hasOlderError: boolean; connected: boolean
}) {
  return s.positioned && !s.hidden && s.mode === 'reading' && s.userScrolling && !s.prependAnchor &&
    s.offsetY <= 48 && options.connected && options.hasNextBefore && !options.loadingOlder && !options.hasOlderError
}
