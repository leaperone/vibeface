import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotMessage } from '@vibeface/client/bots.ts'
import type { KeyValue } from '@vibeface/client/lib/platform.ts'
import {
  createPinRecord,
  createPinStore,
  decodePins,
  formatQuoteForDraft,
  isEphemeralMessageId,
  locatePinnedMessage,
  pinScopeKey,
  previewText,
  resolvePinnedMessage,
} from '../features/chat/bot-im-pins.ts'
import {
  applyBeginDrag,
  applyBeginPrepend,
  applyContentSizeChange,
  applyEndDrag,
  applyJumpToLatest,
  applyJumpToMessage,
  applyJumpToTop,
  applyLayoutChange,
  applyMessagesChanged,
  applyMomentumEnd,
  applyReturnToPrior,
  applyRowLayout,
  applyScrollPosition,
  applySendInitiated,
  createBotScrollState,
  applyCancelPrepend,
  applyScrollToTop,
  selectScrollControls,
  setScrollHidden,
  shouldAutoLoadOlder,
} from '../features/chat/bot-im-scroll.ts'

function memoryStorage(initial: Record<string, string> = {}): KeyValue & { map: Map<string, string> } {
  const map = new Map<string, string>(Object.entries(initial))
  return {
    map,
    getItem(key) {
      return map.get(key) ?? null
    },
    setItem(key, value) {
      map.set(key, value)
    },
  }
}

function msg(
  id: string,
  role: BotMessage['role'] = 'assistant',
  content = `message ${id}`,
  createdAtMs = 1000,
  callRef?: string,
): BotMessage {
  return {
    message_id: id,
    role,
    content,
    created_at_ms: createdAtMs,
    proposals: [],
    ...(callRef ? { call_ref: callRef } : {}),
  }
}


test('initial open and scope switch reveal latest immediately and follow content/layout resizes', () => {
  let state = createBotScrollState('scope-a')
  state = applyMessagesChanged(state, {
    messages: [msg('m1', 'user', 'hi', 1000), msg('m2', 'assistant', 'hello', 2000)],
    hasThread: true,
  }).state

  const open = applyContentSizeChange(state, 1200)
  state = open.state
  assert.deepEqual(open.command, { type: 'scrollToEnd', animated: false })
  assert.equal(state.positioned, true)
  assert.equal(state.mode, 'following')

  state = applyLayoutChange(state, 700).state
  const keyboardShrink = applyLayoutChange(state, 420)
  state = keyboardShrink.state
  assert.deepEqual(keyboardShrink.command, { type: 'scrollToEnd', animated: false })

  const grew = applyContentSizeChange(state, 1380)
  state = grew.state
  assert.deepEqual(grew.command, { type: 'scrollToEnd', animated: false })

  state = createBotScrollState('scope-b')
  assert.equal(state.positioned, false)
  assert.equal(state.mode, 'following')
  assert.equal(state.unreadCount, 0)
  assert.equal(state.returnAnchor, null)
})

test('user drag up disengages following, counts only real unread messages (not sending-*), and returning to bottom resumes', () => {
  let state = createBotScrollState('scope-a')
  const baseMessages = [msg('m1', 'user', 'a', 1000), msg('m2', 'assistant', 'b', 2000)]
  state = applyMessagesChanged(state, { messages: baseMessages, hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1500).state
  state = applyScrollPosition(state, { offsetY: 1000, contentHeight: 1500, layoutHeight: 500 })

  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 600, contentHeight: 1500, layoutHeight: 500 })
  state = applyEndDrag(state)
  assert.equal(state.mode, 'reading')

  const withSending = applyMessagesChanged(state, {
    messages: [...baseMessages, msg('sending-bot-1', 'user', 'draft', 2500)],
    hasThread: true,
  })
  state = withSending.state
  assert.equal(withSending.command, null)
  assert.equal(state.unreadCount, 0)

  const withReplies = applyMessagesChanged(state, {
    messages: [...baseMessages, msg('m3', 'user', 'q', 3000), msg('m4', 'assistant', 'a', 4000)],
    hasThread: true,
  })
  state = withReplies.state
  assert.equal(withReplies.command, null)
  assert.equal(state.unreadCount, 2)
  assert.equal(selectScrollControls(state).showJumpLatest, true)
  assert.equal(selectScrollControls(state).unreadCount, 2)

  state = applyScrollPosition(state, { offsetY: 960, contentHeight: 1500, layoutHeight: 500 })
  assert.equal(state.mode, 'following')
  assert.equal(state.unreadCount, 0)
  assert.equal(selectScrollControls(state).showJumpLatest, false)
})

test('send initiation immediately reveals latest, while late completion does not steal scroll if user dragged up', () => {
  let state = createBotScrollState('scope-a')
  const msgs = [msg('m1', 'user', 'hi', 1000), msg('m2', 'assistant', 'yo', 2000)]
  state = applyMessagesChanged(state, { messages: msgs, hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1500).state
  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 400, contentHeight: 1500, layoutHeight: 500 })
  state = applyEndDrag(state)
  assert.equal(state.mode, 'reading')

  const sent = applySendInitiated(state, { animated: true })
  state = sent.state
  assert.equal(state.mode, 'following')
  assert.deepEqual(sent.command, { type: 'scrollToEnd', animated: true })

  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 300, contentHeight: 1500, layoutHeight: 500 })
  state = applyEndDrag(state)
  assert.equal(state.mode, 'reading')

  const lateReply = applyMessagesChanged(state, {
    messages: [...msgs, msg('m3', 'assistant', 'done', 5000)],
    hasThread: true,
  })
  assert.equal(lateReply.command, null)
  assert.equal(lateReply.state.mode, 'reading')
  assert.equal(lateReply.state.unreadCount, 1)
})

test('explicit jumps record return-to-prior anchor, cancel on user drag, and stay blocked while hidden settings', () => {
  let state = createBotScrollState('scope-a')
  const msgs = [msg('m1', 'user', '1', 1000), msg('m2', 'assistant', '2', 2000), msg('m3', 'user', '3', 3000)]
  state = applyMessagesChanged(state, { messages: msgs, hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1800).state
  state = applyRowLayout(state, 'm1', { y: 40, height: 80 }).state
  state = applyRowLayout(state, 'm2', { y: 620, height: 90 }).state
  state = applyRowLayout(state, 'm3', { y: 1500, height: 90 }).state

  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 600, contentHeight: 1800, layoutHeight: 500 })
  state = applyEndDrag(state)
  assert.equal(state.mode, 'reading')
  assert.equal(selectScrollControls(state).showJumpTop, true)

  const toLatest = applyJumpToLatest(state, { animated: true })
  state = toLatest.state
  assert.deepEqual(toLatest.command, { type: 'scrollToEnd', animated: true })
  assert.equal(state.mode, 'jumping')
  assert.deepEqual(state.returnAnchor, { kind: 'message', messageId: 'm2', offsetInViewport: 20 })
  assert.equal(selectScrollControls(state).showReturnPrior, true)

  state = applyMomentumEnd(state)
  assert.equal(state.mode, 'following')
  const returned = applyReturnToPrior(state, { animated: false })
  state = returned.state
  assert.deepEqual(returned.command, { type: 'scrollTo', y: 600, animated: false })
  assert.equal(returned.highlightMessageId, 'm2')
  assert.equal(state.returnAnchor, null)

  const pendingJump = applyJumpToMessage(state, { messageId: 'm-older', animated: true })
  state = pendingJump.state
  assert.equal(pendingJump.command, null)
  assert.equal(state.pendingJump?.messageId, 'm-older')
  state = applyBeginDrag(state)
  assert.equal(state.pendingJump, null)
  assert.equal(state.mode, 'reading')

  const deferred = applyJumpToMessage(state, { messageId: 'm-older', animated: false })
  state = deferred.state
  const laidOut = applyRowLayout(state, 'm-older', { y: 120, height: 60 })
  state = laidOut.state
  assert.deepEqual(laidOut.command, { type: 'scrollTo', y: 96, animated: false })
  assert.equal(laidOut.highlightMessageId, 'm-older')

  state = setScrollHidden(state, true)
  const blockedTop = applyJumpToTop(state, { animated: true })
  assert.equal(blockedTop.command, null)
  const blockedMsg = applyJumpToMessage(state, { messageId: 'm1', animated: true })
  assert.equal(blockedMsg.command, null)
})

test('prepend anchor preserves visible row position even when tail grows simultaneously', () => {
  let state = createBotScrollState('scope-a')
  const initial = [msg('m10', 'user', '10', 1000), msg('m11', 'assistant', '11', 2000)]
  state = applyMessagesChanged(state, { messages: initial, hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1000).state
  state = applyRowLayout(state, 'm10', { y: 120, height: 80 }).state
  state = applyRowLayout(state, 'm11', { y: 220, height: 80 }).state

  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 100, contentHeight: 1000, layoutHeight: 500 })
  state = applyEndDrag(state)

  state = applyBeginPrepend(state)
  assert.equal(state.prependAnchor?.anchorMessageId, 'm10')
  assert.equal(state.prependAnchor?.anchorOffsetInViewport, 20)

  const nextMsgs = [
    msg('m8', 'user', '8', 800),
    msg('m9', 'assistant', '9', 900),
    ...initial,
    msg('m12', 'assistant', '12', 3000),
  ]
  state = applyMessagesChanged(state, { messages: nextMsgs, hasThread: true }).state
  state = applyContentSizeChange(state, 1500).state
  const restored = applyRowLayout(state, 'm10', { y: 420, height: 80 })
  state = restored.state
  assert.deepEqual(restored.command, { type: 'scrollTo', y: 400, animated: false })
  assert.equal(state.prependAnchor, null)
  assert.equal(state.unreadCount, 1)
})

test('top auto-load older respects reading mode, errors, offline, and hidden state', () => {
  let state = createBotScrollState('scope-a')
  state = applyMessagesChanged(state, { messages: [msg('m1')], hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1200).state
  state = applyBeginDrag(state)
  state = applyScrollPosition(state, { offsetY: 20, contentHeight: 1200, layoutHeight: 500 })
  state = applyEndDrag(state)

  assert.equal(
    shouldAutoLoadOlder(state, { hasNextBefore: true, loadingOlder: false, hasOlderError: false, connected: true }),
    true,
  )
  assert.equal(
    shouldAutoLoadOlder(state, { hasNextBefore: true, loadingOlder: false, hasOlderError: true, connected: true }),
    false,
  )
  assert.equal(
    shouldAutoLoadOlder(state, { hasNextBefore: true, loadingOlder: false, hasOlderError: false, connected: false }),
    false,
  )
  assert.equal(
    shouldAutoLoadOlder(setScrollHidden(state, true), {
      hasNextBefore: true,
      loadingOlder: false,
      hasOlderError: false,
      connected: true,
    }),
    false,
  )
})


test('pin storage scopes strictly to [network,device,bot], stores no message text, and handles corrupt data', () => {
  const storage = memoryStorage()
  const store = createPinStore(storage)

  assert.equal(pinScopeKey({ networkId: '', deviceId: 'dev-1', botId: 'bot-1' }), null)
  assert.equal(pinScopeKey({ networkId: 'net-1', deviceId: null, botId: 'bot-1' }), null)
  assert.equal(pinScopeKey({ networkId: 'net-1', deviceId: 'dev-1', botId: undefined }), null)
  const missingResult = store.toggle({ networkId: null, deviceId: 'dev-1', botId: 'bot-1' }, msg('m1', 'user', 'secret text'))
  assert.equal(missingResult.persisted, false)
  assert.equal(storage.map.size, 0)

  const scopeA = { networkId: 'net-1', deviceId: 'dev-1', botId: 'bot-a' }
  const scopeB = { networkId: 'net-1', deviceId: 'dev-1', botId: 'bot-b' }
  const secretContent = 'TOP_SECRET_MESSAGE_BODY_DO_NOT_STORE'
  const toggled = store.toggle(scopeA, msg('m1', 'user', secretContent, 1234))
  assert.equal(toggled.pinned, true)
  assert.equal(toggled.persisted, true)
  assert.equal(store.load(scopeB).length, 0)

  const rawStored = storage.getItem(pinScopeKey(scopeA)!)!
  assert.equal(rawStored.includes(secretContent), false)
  assert.equal(rawStored.includes('content'), false)

  assert.deepEqual(decodePins('not-json{'), [])
  assert.deepEqual(decodePins('{"not":"array"}'), [])
  assert.deepEqual(
    decodePins(
      JSON.stringify([
        { key: 'bad', messageId: 'sending-1', role: 'user', createdAtMs: 1, pinnedAtMs: 2 },
        { key: 'bad-role', messageId: 'm2', role: 'system', createdAtMs: 1, pinnedAtMs: 2 },
        { key: 'msg:m3', messageId: 'm3', role: 'assistant', createdAtMs: 100, pinnedAtMs: 200 },
        { key: 'msg:m3', messageId: 'm3', role: 'assistant', createdAtMs: 100, pinnedAtMs: 201 },
      ]),
    ),
    [{ key: 'msg:m3', messageId: 'm3', role: 'assistant', createdAtMs: 100 }],
  )
})

test('ephemeral sending-* rows are excluded and phone turns keep stable identity across node import without matching report-*', () => {
  assert.equal(isEphemeralMessageId('sending-bot-1'), true)
  assert.equal(createPinRecord(msg('sending-bot-1', 'user', 'draft')), null)

  const phoneUser = msg('phone-uuid-1', 'user', 'hello offline', 1000, 'phone-uuid-1')
  const phoneAssistant = msg('reply-phone-uuid-1', 'assistant', 'reply offline', 1001)
  const phonePinUser = createPinRecord(phoneUser, [phoneUser, phoneAssistant])!
  const phonePinAssistant = createPinRecord(phoneAssistant, [phoneUser, phoneAssistant])!

  assert.equal(phonePinUser.key, 'phone:phone-uuid-1:user')
  assert.equal(phonePinAssistant.key, 'phone:phone-uuid-1:assistant')

  const nodeUser = msg('turn-42', 'user', 'hello offline', 1000, 'phone-uuid-1')
  const ticketReport = msg('report-ticket-9', 'assistant', 'ticket report', 1000)
  const nodeAssistant = msg('reply-turn-42', 'assistant', 'reply offline', 1001)
  const importedMessages = [nodeUser, ticketReport, nodeAssistant]

  assert.equal(resolvePinnedMessage(phonePinUser, importedMessages)?.message_id, 'turn-42')
  assert.equal(resolvePinnedMessage(phonePinAssistant, importedMessages)?.message_id, 'reply-turn-42')

  assert.equal(resolvePinnedMessage(phonePinAssistant, [nodeUser, ticketReport]), null)

  assert.equal(createPinRecord(nodeAssistant, importedMessages)?.key, 'phone:phone-uuid-1:assistant')
})


test('locatePinnedMessage paginates via loadOlderMessages with live state reread, cursor/error/abort/offline guards, and never removes missing pins', async () => {
  const storage = memoryStorage()
  const store = createPinStore(storage)
  const scope = { networkId: 'n1', deviceId: 'd1', botId: 'b1' }
  const targetPin = createPinRecord(msg('reply-phone-old', 'assistant', 'old reply', 500))!
  store.save(scope, [targetPin])

  let pages: BotMessage[][] = [
    [msg('m20', 'user', 'newest', 2000), msg('reply-m20', 'assistant', 'newest reply', 2001)],
  ]
  let cursor: string | null = 'c-1'
  let calls = 0
  const found = await locatePinnedMessage({
    pin: targetPin,
    readLiveState: () => ({
      messages: pages.flat(),
      nextBefore: cursor,
      connected: true,
      loadingOlder: false,
      olderError: null,
    }),
    loadOlderMessages: async () => {
      calls += 1
      if (calls === 1) {
        pages = [[msg('m10', 'user', 'mid', 1000)], ...pages]
        cursor = 'c-2'
      } else {
        pages = [
          [msg('turn-1', 'user', 'old q', 500, 'phone-old'), msg('reply-turn-1', 'assistant', 'old reply', 501)],
          ...pages,
        ]
        cursor = null
      }
    },
    isAborted: () => false,
  })
  assert.deepEqual(found, { status: 'found', messageId: 'reply-turn-1', pagesLoaded: 2 })

  const noProgress = await locatePinnedMessage({
    pin: targetPin,
    readLiveState: () => ({
      messages: [msg('m20')],
      nextBefore: 'stuck-cursor',
      connected: true,
      loadingOlder: false,
      olderError: null,
    }),
    loadOlderMessages: async () => {},
    isAborted: () => false,
  })
  assert.deepEqual(noProgress, { status: 'not_found', reason: 'no_progress' })

  let errorState: string | null = null
  const errored = await locatePinnedMessage({
    pin: targetPin,
    readLiveState: () => ({
      messages: [msg('m20')],
      nextBefore: 'c-1',
      connected: true,
      loadingOlder: false,
      olderError: errorState,
    }),
    loadOlderMessages: async () => {
      errorState = '网络连接失败'
    },
    isAborted: () => false,
  })
  assert.deepEqual(errored, { status: 'error', message: '网络连接失败' })

  const offline = await locatePinnedMessage({
    pin: targetPin,
    readLiveState: () => ({
      messages: [msg('m20')],
      nextBefore: 'c-1',
      connected: false,
      loadingOlder: false,
      olderError: null,
    }),
    loadOlderMessages: async () => {
      assert.fail('should not call loadOlderMessages while offline')
    },
    isAborted: () => false,
  })
  assert.deepEqual(offline, { status: 'offline' })

  let abortedFlag = false
  const aborted = await locatePinnedMessage({
    pin: targetPin,
    readLiveState: () => ({
      messages: [msg('m20')],
      nextBefore: 'c-1',
      connected: true,
      loadingOlder: false,
      olderError: null,
    }),
    loadOlderMessages: async () => {
      abortedFlag = true
    },
    isAborted: () => abortedFlag,
  })
  assert.deepEqual(aborted, { status: 'aborted' })

  assert.equal(store.load(scope).length, 1)
  assert.equal(store.load(scope)[0].key, targetPin.key)
})


test('formatQuoteForDraft preserves existing draft text and truncates overly long quotes cleanly', () => {
  assert.equal(formatQuoteForDraft('', '第一行\n第二行', '助手'), '> 助手：\n> 第一行\n> 第二行\n\n')
  assert.equal(
    formatQuoteForDraft('我原本写到一半的草稿', '需要引用的内容', '你'),
    '> 你：\n> 需要引用的内容\n\n我原本写到一半的草稿',
  )
  assert.equal(
    formatQuoteForDraft('> 你：\n> 第一条\n\n补充说明', '第二条'),
    '> 你：\n> 第一条\n\n补充说明\n\n> 第二条\n\n',
  )
  assert.equal(formatQuoteForDraft('保留原文', '   \n  '), '保留原文')
  assert.equal(previewText('  hello   world \n line2  ', 12), 'hello world…')
})

function longThread() {
  let state = applyMessagesChanged(createBotScrollState('one'), {
    messages: [msg('first'), msg('last')], hasThread: true,
  }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1500).state
  state = applyRowLayout(state, 'first', { y: 20, height: 800 }).state
  state = applyRowLayout(state, 'last', { y: 1280, height: 150 }).state
  return applyScrollPosition(state, { offsetY: 1000, contentHeight: 1500, layoutHeight: 500 })
}

test('a short flick can leave the bottom after the finger has lifted', () => {
  let state = applyBeginDrag(longThread())
  state = applyScrollPosition(state, { offsetY: 950, contentHeight: 1500, layoutHeight: 500 })
  state = applyEndDrag(state)
  state = applyScrollPosition(state, { offsetY: 300, contentHeight: 1500, layoutHeight: 500 })
  const reply = applyMessagesChanged(state, { messages: [msg('first'), msg('last'), msg('reply')], hasThread: true })
  assert.equal(reply.command, null)
  assert.equal(reply.state.unreadCount, 1)
})

test('row layout before content resize preserves a prepend without snapping to the tail', () => {
  let state = applyJumpToTop(longThread(), { animated: false }).state
  state = applyBeginPrepend(state)
  state = applyMessagesChanged(state, { messages: [msg('older'), msg('first'), msg('last'), msg('reply')], hasThread: true }).state
  const restored = applyRowLayout(state, 'first', { y: 1520, height: 800 })
  assert.deepEqual(restored.command, { type: 'scrollTo', y: 1500, animated: false })
  const resized = applyContentSizeChange(restored.state, 3250)
  assert.equal(resized.command, null)
  assert.equal(resized.state.unreadCount, 1)
})

test('the bottom pin clamps to a reachable offset and follows the next reply', () => {
  const current = applyJumpToMessage(longThread(), { messageId: 'last', animated: false })
  assert.deepEqual(current.command, { type: 'scrollTo', y: 1000, animated: false })
  assert.equal(current.state.mode, 'following')
  assert.equal(applyContentSizeChange(current.state, 1600).command?.type, 'scrollToEnd')
})

test('pin changes survive reopening, remain isolated, and do not erase other pins on a read failure', () => {
  const storage = memoryStorage()
  const scope = { networkId: 'a', deviceId: 'one', botId: 'bot' }
  const store = createPinStore(storage)
  store.toggle(scope, msg('a'))
  store.toggle(scope, msg('b'))
  const reopened = createPinStore(storage)
  assert.deepEqual(reopened.load(scope).map(p => p.messageId), ['b', 'a'])
  assert.deepEqual(reopened.load({ ...scope, networkId: 'b' }), [])
  assert.deepEqual(reopened.load({ ...scope, deviceId: 'two' }), [])
  const broken = createPinStore({ ...storage, getItem() { throw Error('read failed') } })
  assert.equal(broken.toggle(scope, msg('c')).persisted, false)
  reopened.remove(scope, 'msg:b')
  assert.deepEqual(store.load(scope).map(p => p.messageId), ['a'])
})

test('importing an offline turn does not create unread messages', () => {
  const local = [msg('phone-x', 'user', 'ask', 1000, 'phone-x'), msg('reply-phone-x')]
  let state = applyMessagesChanged(createBotScrollState('one'), { messages: local, hasThread: true }).state
  state = applyContentSizeChange(state, 1800).state
  state = applyJumpToTop(state, { animated: false }).state
  const synced = [msg('turn', 'user', 'ask', 2000, 'phone-x'), msg('reply-turn', 'assistant', 'reply', 2001)]
  assert.equal(applyMessagesChanged(state, { messages: synced, hasThread: true }).state.unreadCount, 0)
})

test('an unloaded pin waits for both the target row and the new content bounds', () => {
  for (const animated of [false, true]) {
    const pending = applyJumpToMessage(longThread(), { messageId: 'pin', animated })
    const measured = applyRowLayout(pending.state, 'pin', { y: 2500, height: 90 })
    assert.equal(measured.command, null)
    const resized = applyContentSizeChange(measured.state, 4500)
    assert.deepEqual(resized.command, { type: 'scrollTo', y: 2476, animated })
    assert.equal(resized.highlightMessageId, 'pin')
    assert.equal(resized.state.pendingJump, null)
    assert.equal(applyContentSizeChange(resized.state, 4600).command, null)
  }
})

test('a failed page request at the bottom keeps follow enabled', () => {
  const state = applyCancelPrepend(applyBeginPrepend(longThread()))
  assert.equal(applyContentSizeChange(state, 2000).command?.type, 'scrollToEnd')
})

test('ending a drag without momentum exposes latest when a long reply moves the edge away', () => {
  const down = applyBeginDrag(longThread())
  const reply = applyContentSizeChange(down, 2200)
  assert.equal(reply.command, null)
  const released = applyEndDrag(reply.state, { offsetY: 992, layoutHeight: 500, contentHeight: 2200 })
  assert.equal(selectScrollControls(released).showJumpLatest, true)
})

test('an iOS status bar tap suspends following without a drag event', () => {
  const state = applyScrollToTop(longThread())
  assert.equal(selectScrollControls(state).showJumpLatest, true)
  assert.equal(applyContentSizeChange(state, 1800).command, null)
})

test('a new page cannot clamp the target against the previous bottom even when it fits the old bounds', () => {
  for (const animated of [true, false]) {
    for (const rowFirst of [true, false]) {
      let state = applyMessagesChanged(longThread(), {
        hasThread: true, messages: [msg('pin'), msg('first'), msg('last')],
      }).state
      state = applyJumpToMessage(state, { messageId: 'pin', animated }).state
      const row = { y: 1250, height: 100 }
      const first = rowFirst ? applyRowLayout(state, 'pin', row) : applyContentSizeChange(state, 4500)
      assert.equal(first.command, null)
      const second = rowFirst ? applyContentSizeChange(first.state, 4500) : applyRowLayout(first.state, 'pin', row)
      assert.deepEqual(second.command, { type: 'scrollTo', y: 1226, animated })
      assert.equal(second.highlightMessageId, 'pin')
    }
  }
})

test('a delayed animation end cannot detach a newly opened chat from its latest reply', () => {
  const messages = [msg('one', 'user', 'hello', 1)]
  let state = applyMessagesChanged(createBotScrollState('chat'), { messages, hasThread: true }).state
  state = applyLayoutChange(state, 500).state
  state = applyContentSizeChange(state, 1200).state
  // iOS can end the old scroll before delivering the new bottom offset.
  state = applyMomentumEnd(state)
  assert.equal(state.mode, 'following')
  const next = applyMessagesChanged(state, {
    messages: [...messages, msg('two', 'assistant', 'ok', 2)], hasThread: true,
  })
  assert.equal(next.command?.type, 'scrollToEnd')
  assert.equal(selectScrollControls(next.state).showJumpLatest, false)
})
