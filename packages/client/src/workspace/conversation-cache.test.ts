import assert from 'node:assert/strict'
import test from 'node:test'
import { clearConversationCacheMemory, conversationCacheStorageKey, conversationSlotKey, createConversationCache } from './conversation-cache.ts'
import { ConversationReadOwner, markVisibleMessagesRead, observedMessagesLimit, readConversationSnapshot } from './conversation-read.ts'
import { completeHistory } from './history-fixture.ts'
import { mergeHistoryPage } from './history.ts'
import { parseConversation, parseHistoryPage } from './model.ts'
import type { ConversationPayload, NotificationRecord } from './types.ts'

const scope = { networkId: 'network', deviceId: 'phone' }
const key = (conversationId: string) => ({ ...scope, conversationId })
function storage() {
  const values = new Map<string, string>()
  return { values, getItem: (name: string) => values.get(name) ?? null, setItem: (name: string, value: string) => { values.set(name, value) } }
}
const message = (id: string, rank = 1) => ({ message_id: id, event_hash: `event-${id}`, role: 'assistant', text: id, created_at_ms: rank, rank: String(rank).padStart(20, '0') })
function raw(conversationId = 'A', extra: Record<string, unknown> = {}) {
  return {
    conversation: { conversation_id: conversationId, owner: 'owner', owner_epoch: 1, title: '' }, history_authority: 'authority', history: completeHistory(),
    messages: [message(conversationId)], works: [], deliveries: [], checks: [], local_node: 'entry', changes: [], overwritten: [],
    scheduler: { jobs: [], scope_jobs: [], unanswered: [] },
    bot_settings: { skills: [], schedules: [], memory: [], memory_conflicts: [], memory_sync_conflicts: { items: [], has_more: false } },
    sent: [], sent_coverage: { scope: 'main', omitted: 0 }, questions: [], sessions: [], ...extra,
  }
}
const snapshot = (id = 'A', extra: Record<string, unknown> = {}) => parseConversation(raw(id, extra), id)
const deferred = () => {
  let resolve: (value: unknown) => void = () => {}, reject: (caught: unknown) => void = () => {}
  const promise = new Promise<unknown>((done, fail) => { resolve = done; reject = fail })
  return { promise, resolve, reject }
}

test('cold startup restores validated snapshots, authority, pagination and save time without confirming a read', async () => {
  const local = storage(), first = createConversationCache({ storage: local, now: () => 1234 })
  const bounded = snapshot('A', { history: { ...completeHistory(), messages: { next_cursor: 'before-A', complete: false } } })
  first.save({ ...key('A'), payload: bounded })
  first.save({ ...key('B'), payload: snapshot('B') })
  const cache = createConversationCache({ storage: local }), owner = new ConversationReadOwner()
  assert.deepEqual(cache.read(key('A')), { ...key('A'), savedAt: 1234, payload: bounded })
  assert.deepEqual(cache.all(scope).map((item) => item.conversationId), ['A', 'B'])
  assert.equal(owner.confirmed(), false)
  const writes: string[] = []
  await markVisibleMessagesRead({ owner, messageIds: ['A'], messages: bounded.messages, notifications: [{ notification_id: 'event-A', conversation_id: 'A', kind: 'manager_response', text: 'reply' }], conversationId: 'A', current: () => true, acknowledge: async (item) => { writes.push(item.notification_id) } })
  assert.deepEqual(writes, [])
  assert.equal(owner.confirmed(), false)
})

test('network, device and conversation keys isolate equal IDs and scoped clearing survives restart', () => {
  const local = storage(), cache = createConversationCache({ storage: local })
  cache.save({ ...key('A'), payload: snapshot('A') })
  cache.save({ ...key('A'), networkId: 'other-network', payload: snapshot('A', { messages: [message('other-network')] }) })
  cache.save({ ...key('A'), deviceId: 'other-phone', payload: snapshot('A', { messages: [message('other-phone')] }) })
  cache.save({ ...key('B'), payload: snapshot('B') })
  assert.equal(cache.read({ ...key('A'), networkId: 'missing' }), null)
  assert.equal(cache.read({ ...key('A'), deviceId: 'other-phone' })?.payload.messages[0]?.message_id, 'other-phone')
  cache.clear(key('A'))
  assert.deepEqual(cache.all(scope).map((item) => item.conversationId), ['B'])
  cache.clear(scope)
  assert.deepEqual(createConversationCache({ storage: local }).all(scope), [])
  assert.equal(cache.all({ ...scope, networkId: 'other-network' }).length, 1)
  assert.equal(cache.all({ ...scope, deviceId: 'other-phone' }).length, 1)
})

test('corrupt JSON, invalid timestamps, identity mismatches, stale revisions and invalid payloads never become display records', () => {
  const valid = { ...key('A'), savedAt: 0, revision: 1, payload: snapshot() }
  const validSize = new TextEncoder().encode(JSON.stringify(valid)).length
  const validIndex = JSON.stringify([[0, 1, scope.networkId, scope.deviceId, 'A', 0, validSize]])
  const shown = (index: string, value: unknown = valid) => {
    const local = storage()
    local.setItem(conversationSlotKey(0), typeof value === 'string' ? value : JSON.stringify(value))
    local.setItem(conversationCacheStorageKey, index)
    return createConversationCache({ storage: local }).read(key('A'))
  }
  assert.equal(shown(validIndex)?.savedAt, 0)
  for (const index of ['{', '{}', '[[0]]', '[[0,1]]', '[[-1,1,"network","phone","A",0,10]]', '[[0.5,1,"network","phone","A",0,10]]', '[[0,"1","network","phone","A",0,10]]', '[[0,2,"network","phone","A",0,10]]', '[[0,1,"network","phone","A",-1,10]]', '[[0,1,"network","phone","A",0,0]]']) assert.equal(shown(index), null)
  for (const value of ['{', 'null', '', { ...valid, savedAt: -1 }, { ...valid, payload: snapshot('B') }, { ...valid, payload: { ...snapshot(), history: {} } }, { ...valid, revision: 2 }, { ...valid, revision: undefined }]) {
    assert.equal(shown(validIndex, value), null)
  }
  const local = storage(), cache = createConversationCache({ storage: local })
  cache.save({ ...key('A'), payload: snapshot() })
  const good: unknown = JSON.parse(local.getItem(conversationCacheStorageKey) ?? 'null')
  assert.ok(Array.isArray(good))
  local.setItem(conversationCacheStorageKey, JSON.stringify([null, {}, [7, 1, scope.networkId, scope.deviceId, 'missing', 1, 10], ...good]))
  assert.equal(cache.all(scope).length, 1)
  assert.throws(() => cache.save({ ...key('A'), payload: snapshot('B') }))
})

test('capacity eviction drops whole conversations and preserves truthful history coverage', () => {
  const local = storage(), cache = createConversationCache({ storage: local, maxConversations: 2 })
  for (const id of ['A', 'B', 'C']) cache.save({ ...key(id), payload: snapshot(id) })
  assert.deepEqual(cache.all(scope).map((item) => item.conversationId), ['B', 'C'])
  const size = cache.stats(scope).bytes
  assert.equal(size, [...local.values].filter(([name]) => name !== conversationCacheStorageKey).reduce((sum, [, value]) => sum + new TextEncoder().encode(value).length, 0))
  assert.deepEqual(createConversationCache({ storage: local, maxBytes: size - 1 }).all(scope).map((item) => item.conversationId), ['C'], 'the oldest whole conversation goes first')
  const bounded = createConversationCache({ storage: local, maxBytes: size, maxConversations: 2 })
  bounded.save({ ...key('huge'), payload: snapshot('huge', { messages: [message('x'.repeat(size))] }) })
  bounded.save({ ...key('B'), payload: snapshot('B', { messages: [message('x'.repeat(size))] }) })
  assert.deepEqual(bounded.all(scope).map((item) => item.conversationId), ['B', 'C'])
  assert.ok(bounded.stats(scope).bytes <= size)
  assert.equal(bounded.read(key('C'))?.payload.history.messages.complete, true)
  for (let index = 0; index < 8; index += 1) cache.save({ ...key(`R${index}`), payload: snapshot(`R${index}`) })
  assert.ok(local.values.size <= 4, 'evicted slots are reused, so storage holds the index and at most one slot beyond the limit')
  bounded.clear(scope)
  assert.equal(bounded.stats(scope).conversations, 0)
  assert.throws(() => createConversationCache({ storage: local, maxConversations: 0 }))
})

test('a save writes only its own conversation and the small index; replaced and cleared copies are blanked', () => {
  const local = storage(), writes: [string, string][] = []
  const cache = createConversationCache({ storage: { getItem: local.getItem, setItem: (name, value) => { writes.push([name, value]); local.setItem(name, value) } } })
  for (const id of ['A', 'B', 'C']) cache.save({ ...key(id), payload: snapshot(id, { messages: [message(`${id}-text`)] }) })
  writes.length = 0
  cache.save({ ...key('B'), payload: snapshot('B', { messages: [message('B-new')] }) })
  assert.deepEqual(writes.map(([name, value]) => [name, value.includes('B-new'), /[AC]-text/.test(value)]), [
    [conversationSlotKey(3), true, false], [conversationCacheStorageKey, false, false], [conversationSlotKey(1), false, false],
  ])
  assert.ok((local.getItem(conversationCacheStorageKey) ?? '').length < 256)
  assert.equal(local.getItem(conversationSlotKey(1)), '')
  assert.deepEqual(createConversationCache({ storage: local }).all(scope).map((item) => [item.conversationId, item.payload.messages[0]?.message_id]), [['A', 'A-text'], ['C', 'C-text'], ['B', 'B-new']])
  cache.clear(scope)
  assert.ok([...local.values.values()].every((value) => !/-text|-new/.test(value)), 'cleared conversations leave no readable copy')
})

test('clearing also blanks a slot a crash left written but never indexed', () => {
  const local = storage()
  const cache = createConversationCache({ storage: local })
  cache.save({ ...key('A'), payload: snapshot('A', { messages: [message('A-text')] }) })
  local.setItem(conversationSlotKey(1), local.getItem(conversationSlotKey(0)) ?? '')
  cache.clear(scope)
  assert.ok([...local.values.values()].every((value) => !value.includes('A-text')), 'an orphaned slot leaves no readable copy')
})

test('another cache instance keeps unchanged snapshots and rereads only the conversation that was rewritten', () => {
  const local = storage(), reads: string[] = []
  const writer = createConversationCache({ storage: local })
  const reader = createConversationCache({ storage: { getItem: (name) => { reads.push(name); return local.getItem(name) }, setItem: local.setItem } })
  for (const id of ['A', 'B']) writer.save({ ...key(id), payload: snapshot(id) })
  const [a, b] = reader.all(scope)
  reads.length = 0
  assert.deepEqual(reader.all(scope), [a, b])
  assert.equal(reader.all(scope)[1], b)
  assert.deepEqual(reads, [conversationCacheStorageKey, conversationCacheStorageKey])
  writer.save({ ...key('B'), payload: snapshot('B', { messages: [message('B-new')] }) })
  reads.length = 0
  const [first, second] = reader.all(scope)
  assert.equal(first, a)
  assert.equal(second?.payload.messages[0]?.message_id, 'B-new')
  assert.deepEqual(reads, [conversationCacheStorageKey, conversationSlotKey(2)])
  writer.clear(key('A'))
  assert.deepEqual(reader.all(scope).map((item) => item.conversationId), ['B'])
  assert.equal(reader.read(key('B'))?.payload.messages[0]?.message_id, 'B-new')
  const counted = { getItem: (name: string) => { reads.push(name); return local.getItem(name) }, setItem: local.setItem }
  const owner = createConversationCache({ storage: counted }), sibling = createConversationCache({ storage: counted })
  assert.equal(owner.read(key('B'))?.payload.messages[0]?.message_id, 'B-new')
  owner.save({ ...key('C'), payload: snapshot('C') })
  reads.length = 0
  assert.deepEqual(sibling.all(scope).map((item) => item.conversationId), ['B', 'C'])
  assert.deepEqual(reads, [conversationCacheStorageKey], 'instances over the same storage reuse each other\'s parsed copies')
})

test('cold read, stats and save decode only the targeted slot instead of every cached conversation', () => {
  const local = storage()
  const writer = createConversationCache({ storage: local })
  for (const id of ['A', 'B', 'C']) writer.save({ ...key(id), payload: snapshot(id, { messages: [message(`${id}-body`)] }) })
  const reads: string[] = []
  const cold = createConversationCache({
    storage: {
      getItem: (name) => { reads.push(name); return local.getItem(name) },
      setItem: local.setItem,
    },
  })
  assert.deepEqual(cold.keys(scope), ['A', 'B', 'C'])
  assert.equal(cold.stats(scope).conversations, 3)
  assert.deepEqual(reads, [conversationCacheStorageKey, conversationCacheStorageKey], 'keys and stats read only the lightweight index')
  reads.length = 0
  assert.equal(cold.read(key('B'))?.payload.messages[0]?.message_id, 'B-body')
  assert.deepEqual(reads, [conversationCacheStorageKey, conversationSlotKey(1)], 'read touches only the target slot')
  reads.length = 0
  cold.save({ ...key('C'), payload: snapshot('C', { messages: [message('C-updated')] }) })
  assert.deepEqual(reads, [conversationCacheStorageKey], 'save updates index and evictions without reading untouched slots')
})

test('a failed disk write retains bounded in-memory conversations for immediate switching', () => {
  const local = storage()
  let unavailable = false
  const cache = createConversationCache({ storage: { getItem: local.getItem, setItem: (name, value) => { if (unavailable) throw new Error('disk unavailable'); local.setItem(name, value) } } })
  cache.save({ ...key('A'), payload: snapshot('A') })
  unavailable = true
  assert.throws(() => cache.save({ ...key('B'), payload: snapshot('B') }), /disk unavailable/)
  assert.deepEqual(cache.all(scope).map((item) => item.conversationId), ['A', 'B'])
  assert.deepEqual(createConversationCache({ storage: local }).all(scope).map((item) => item.conversationId), ['A'])
})

test('cache reparses local and owner scheduler jobs without turning merged owner jobs into local jobs', () => {
  const local = storage(), cache = createConversationCache({ storage: local })
  const job = (trigger: string, state: string) => ({ trigger, state, scope: { kind: 'main' } })
  const payload = snapshot('A', { scheduler: { jobs: [job('shared', 'queued')], scope_jobs: [], unanswered: [], remote: { owner: 'owner', reachable: true, jobs: [job('shared', 'running'), job('owner-only', 'completed')], scope_jobs: [] } } })
  cache.save({ ...key('A'), payload })
  const restored = createConversationCache({ storage: local }).read(key('A'))?.payload
  assert.deepEqual(restored, payload)
  assert.deepEqual(restored?.scheduler?.local_jobs.map((item) => [item.trigger, item.state]), [['shared', 'queued']])
  assert.deepEqual(restored?.scheduler?.remote?.jobs.map((item) => item.trigger), ['shared', 'owner-only'])
})

function reader() {
  const cache = createConversationCache({ storage: storage() }), owner = new ConversationReadOwner()
  let activeId = '', generation = 1, network = 'network', displayed: ConversationPayload | null = null, loading = false, error: unknown = null, authorityChanges = 0
  const select = (id: string) => { activeId = id; owner.invalidate(); displayed = cache.read({ ...key(id), networkId: network })?.payload ?? null; error = null; loading = false }
  const read = (reply: Promise<unknown>) => {
    const id = activeId, expectedGeneration = generation, expectedNetwork = network
    return readConversationSnapshot({
      conversationId: id, owner, scope: JSON.stringify([network, id]), snapshot: { current: null }, current: () => activeId === id && generation === expectedGeneration && network === expectedNetwork,
      read: () => reply, shown: () => displayed, loading: (value) => { loading = value }, failed: (caught) => { error = caught }, authorityChanged: () => { authorityChanges += 1 },
      apply: async (payload) => { displayed = payload; cache.save({ ...key(id), networkId: network, payload }); return payload },
    })
  }
  return { cache, owner, select, read, shown: () => displayed, loading: () => loading, error: () => error, authorityChanges: () => authorityChanges, reconnect: () => { generation += 1; owner.invalidate() }, changeNetwork: () => { network = 'other'; owner.invalidate(); displayed = null } }
}

test('cached A/B switching starts B independently and late A cannot overwrite B or its cache', async () => {
  const state = reader()
  for (const id of ['A', 'B']) state.cache.save({ ...key(id), payload: snapshot(id) })
  state.select('A')
  const a = deferred(), oldRead = state.read(a.promise)
  assert.equal(state.shown()?.messages[0]?.message_id, 'A')
  state.select('B')
  assert.equal(state.shown()?.messages[0]?.message_id, 'B')
  assert.equal(state.owner.confirmed(), false)
  const b = deferred(), currentRead = state.read(b.promise)
  b.resolve(raw('B', { messages: [message('B-new')] }))
  await currentRead
  assert.equal(state.loading(), false)
  assert.equal(state.owner.confirmed(), true)
  a.resolve(raw('A', { messages: [message('late-A')] }))
  assert.equal(await oldRead, null)
  assert.equal(state.shown()?.conversation?.conversation_id, 'B')
  assert.equal(state.shown()?.messages[0]?.message_id, 'B-new')
  assert.equal(state.cache.read(key('A'))?.payload.messages[0]?.message_id, 'A')
  assert.equal(state.error(), null)
})

test('newer reads own loading and errors; stale failures and prior connection generations have no effect', async () => {
  const state = reader(); state.select('A')
  const old = deferred(), current = deferred(), first = state.read(old.promise), second = state.read(current.promise)
  old.reject(new Error('old request failed'))
  await first
  assert.equal(state.error(), null)
  assert.equal(state.loading(), true)
  current.resolve(raw())
  await second
  assert.equal(state.loading(), false)
  const reconnecting = deferred(), stale = state.read(reconnecting.promise)
  state.reconnect()
  reconnecting.resolve(raw('A', { messages: [message('old-generation')] }))
  await stale
  assert.equal(state.owner.confirmed(), false)
  assert.equal(state.shown()?.messages[0]?.message_id, 'A')
  const crossing = deferred(), crossNetwork = state.read(crossing.promise)
  state.changeNetwork()
  crossing.resolve(raw())
  await crossNetwork
  assert.equal(state.shown(), null)
  assert.equal(state.cache.all({ ...scope, networkId: 'other' }).length, 0)
})

test('a required current read failure remains explicit and retains the cold cached snapshot without permission', async () => {
  const state = reader(); state.cache.save({ ...key('A'), payload: snapshot() }); state.select('A')
  await assert.rejects(state.read(Promise.reject(new Error('offline'))), /offline/)
  assert.equal(state.shown()?.messages[0]?.message_id, 'A')
  assert.equal(state.loading(), false)
  assert.ok(state.error() instanceof Error)
  assert.equal(state.owner.confirmed(), false)
})

test('reconnect merges cached pages, exposes a disjoint gap, and replaces a changed authority', async () => {
  const state = reader(), bounded = snapshot('A', { history: { ...completeHistory(), messages: { next_cursor: 'before-A', complete: false } } })
  const loaded = mergeHistoryPage(bounded, parseHistoryPage({ conversation_id: 'A', history_authority: 'authority', section: 'messages', items: [message('old', 0)], next_cursor: 'oldest', complete: false }, 'A', 'messages'))
  state.cache.save({ ...key('A'), payload: loaded }); state.select('A')
  await state.read(Promise.resolve(raw('A', { history: bounded.history })))
  assert.deepEqual(state.shown()?.messages.map((item) => item.message_id), ['old', 'A'])
  assert.equal(state.shown()?.history.messages.next_cursor, 'oldest')
  state.reconnect(); state.select('A')
  await state.read(Promise.resolve(raw('A', { messages: [message('disjoint', 20)], history: { ...completeHistory(), messages: { next_cursor: 'gap', complete: false } } })))
  assert.equal(state.shown()?.history.messages.next_cursor, 'gap')
  assert.equal(state.shown()?.history.messages.complete, false)
  assert.equal(state.owner.observedMessage(message('old', 0)), false, 'retained cache rows cannot settle an outbox input')
  assert.equal(state.owner.observedMessage(message('disjoint', 20)), true)
  await state.read(Promise.resolve(raw('A', { history_authority: 'new-authority', messages: [message('new-authority')] })))
  assert.equal(state.authorityChanges(), 1)
  assert.deepEqual(state.shown()?.messages.map((item) => item.message_id), ['new-authority'])
  assert.equal(state.cache.read(key('A'))?.payload.history_authority, 'new-authority')
})

test('viewport acknowledgments require a visible exact event from this connection and never acknowledge questions', async () => {
  const owner = new ConversationReadOwner(), messages = [message('visible'), message('offscreen'), message('cached')]
  const notifications: NotificationRecord[] = [
    ...messages.map((item) => ({ notification_id: item.event_hash, conversation_id: 'A', kind: 'manager_response', text: '' })),
    { notification_id: 'event-visible', conversation_id: 'A', kind: 'question', text: 'answer me' },
    { notification_id: 'event-visible', conversation_id: 'B', kind: 'manager_response', text: '' },
  ]
  owner.confirm(messages.slice(0, 2))
  const acked: NotificationRecord[] = []
  const input = { owner, messageIds: ['visible', 'cached'], messages, notifications, conversationId: 'A', current: () => true, acknowledge: async (item: NotificationRecord) => { acked.push(item) } }
  await markVisibleMessagesRead(input)
  assert.deepEqual(acked.map((item) => [item.notification_id, item.kind]), [['event-visible', 'manager_response']])
  acked.length = 0
  await markVisibleMessagesRead({ ...input, current: () => false })
  await markVisibleMessagesRead({ ...input, messages: [{ ...message('visible'), event_hash: 'unread-replacement' }] })
  assert.deepEqual(acked, [])
  owner.invalidate()
  await markVisibleMessagesRead(input)
  assert.deepEqual(acked, [])
})

test('a foreground or route change during an acknowledgment stops the remaining viewport receipts', async () => {
  const owner = new ConversationReadOwner(), messages = [message('first'), message('second')], acked: string[] = []
  owner.confirm(messages)
  let foreground = true
  await markVisibleMessagesRead({ owner, messageIds: messages.map((item) => item.message_id), messages, notifications: messages.map((item) => ({ notification_id: item.event_hash, conversation_id: 'A', kind: 'manager_response', text: '' })), conversationId: 'A', current: () => foreground, acknowledge: async (item) => { acked.push(item.notification_id); foreground = false } })
  assert.deepEqual(acked, ['event-first'])
})

test('reset and clearConversationCacheMemory release cached parsed slots without breaking shared storage instances', () => {
  const local = storage(), reads: string[] = []
  const tracked = { getItem: (name: string) => { reads.push(name); return local.getItem(name) }, setItem: local.setItem }
  const first = createConversationCache({ storage: tracked })
  const second = createConversationCache({ storage: tracked })
  first.save({ ...key('A'), payload: snapshot('A', { messages: [message('A-body')] }) })
  reads.length = 0
  assert.equal(second.read(key('A'))?.payload.messages[0]?.message_id, 'A-body')
  assert.deepEqual(reads, [conversationCacheStorageKey], 'before clearing memory, sibling reuses parsed slot')

  clearConversationCacheMemory(tracked)
  reads.length = 0
  assert.equal(second.read(key('A'))?.payload.messages[0]?.message_id, 'A-body')
  assert.deepEqual(reads, [conversationCacheStorageKey, conversationSlotKey(0)], 'clearing memory forces re-reading from storage')

  first.reset()
  local.values.clear()
  assert.equal(first.read(key('A')), null)
  assert.deepEqual(first.all(scope), [])
  assert.deepEqual(second.all(scope), [])
})

test('ConversationReadOwner bounds observed messages with LRU eviction', () => {
  const owner = new ConversationReadOwner()
  const batch = Array.from({ length: observedMessagesLimit }, (_, index) => message(`m-${index}`, index + 1))
  owner.confirm(batch)
  assert.equal(owner.observedMessage(batch[0]!), true)
  // Re-confirming m-0 refreshes its LRU position so m-1 is evicted instead
  owner.confirm([batch[0]!, message('m-extra', observedMessagesLimit + 1)])
  assert.equal(owner.observedMessage(batch[0]!), true)
  assert.equal(owner.observedMessage(batch[1]!), false)
  assert.equal(owner.observedMessage(message('m-extra', observedMessagesLimit + 1)), true)
})
