import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotProfile, BotThread } from '@vibeface/client/bots.ts'
import {
  PhoneHistory,
  activeDraftTarget,
  nodeCanReply,
  draftNeedsConfirmation,
  phoneReplies,
  replyModeOf,
  type PhoneLink,
} from '@vibeface/client/bot-history.ts'

const bot: BotProfile = {
  bot_id: 'bot-1', name: 'Example', agent: 'antigravity', revision: 'one', revision_order: '1',
  instructions: 'Be concise', project: 'notes', memory: 'Use Chinese', cwd: '/private',
  call_ref: 'create', updated_at_ms: 12,
}
const thread: BotThread = { bot, messages: [
  { role: 'user', content: 'before', message_id: 'm1', created_at_ms: 1, proposals: [] },
  { role: 'assistant', content: 'answer', message_id: 'm2', created_at_ms: 2, proposals: [] },
  { role: 'error', content: 'private error', message_id: 'm3', created_at_ms: 3, proposals: [] },
  { role: 'assistant', content: 'private report', message_id: 'report-4', created_at_ms: 4, proposals: [] },
] }
const model = { apiBaseUrl: 'https://example.invalid/v1', apiModel: 'fixture', apiKey: 'test-key-never-synced' }
const id = bot.bot_id
function fixture() {
  const values = new Map<string, string>()
  const storage = { getItem: (key: string) => values.get(key) ?? null, setItem: (key: string, value: string) => { values.set(key, value) } }
  const reopen = (network = 'one', device = 'phone') => new PhoneHistory(storage, network, device)
  const history = reopen()
  history.remember([bot], thread)
  history.choose(id, model)
  history.draft(id, 'question')
  return { history, reopen, values, storage }
}

test('offline uses the same bot profile and recent dialogue without ticket reports, keys or tools', async () => {
  const { reopen, values } = fixture()
  const phone = reopen()
  assert.equal(phone.bots[0].name, bot.name)
  let context = ''
  assert.ok(await phone.send(phone.bots[0], null, async (_, messages) => {
    context = JSON.stringify(messages)
    return '{"tickets":[{"title":"plain text only"}]}'
  }))
  for (const word of ['Example', 'Be concise', 'Use Chinese', 'before', 'question']) assert.ok(context.includes(word))
  assert.doesNotMatch(context, /private|test-key|apiBaseUrl/)
  const view = reopen().view(id)
  assert.equal(view.pending, 1)
  assert.deepEqual(view.messages.at(-1)?.proposals, [])
  assert.ok(!JSON.stringify([...values.values()]).includes(model.apiKey))
  for (const other of [reopen('two'), reopen('one', 'tablet')]) {
    assert.equal(other.view(id).messages.length, 0)
    assert.equal(other.view(id).model, undefined)
  }
  assert.equal(reopen().view('other-bot').model, undefined)
})

test('lost acknowledgement reconciles the same pair on the original node without asking twice', async () => {
  const { history, reopen } = fixture()
  let attempts = 0
  const methods: string[] = []
  const link: PhoneLink = {
    node: 'a', current: () => true, refresh: async () => {},
    async rpc(method, params) {
      methods.push(method)
      assert.deepEqual(Object.keys(params).sort(), ['bot_id', 'call_ref', 'content', 'reply'])
      if (method === 'bot_import_turn') throw Error('lost response')
      return { ...params, stored: true }
    },
  }
  await history.send(bot, thread, async () => { attempts++; return 'response' })
  await Promise.all([history.sync(id, link), history.sync(id, link)])
  const recovered = reopen()
  await recovered.sync(id, { ...link, node: 'b', async rpc(method, params) {
    assert.equal(method, 'bot_import_status')
    return { ...params, stored: false }
  } })
  assert.equal(recovered.view(id).pending, 1)
  await recovered.sync(id, link)
  assert.deepEqual(methods, ['bot_import_turn', 'bot_import_status'])
  assert.equal(attempts, 1)
  assert.equal(reopen().view(id).pending, 0)
})

test('receipts are checked, retry uses the original call reference, and imports remain ordered', async () => {
  const { history } = fixture()
  await history.send(bot, thread, async () => 'first')
  history.draft(id, 'another')
  await history.send(bot, thread, async () => 'second')
  const calls: Record<string, unknown>[] = []
  const link: PhoneLink = {
    node: 'a', current: () => true, refresh: async () => {},
    async rpc(method, pair) {
      calls.push(pair)
      if (calls.length === 1) return { stored: true, call_ref: 'wrong', bot_id: id }
      return { ...pair, stored: method === 'bot_import_turn' }
    },
  }
  await history.sync(id, link)
  assert.equal(history.view(id).pending, 2)
  await history.sync(id, link)
  assert.deepEqual(calls.map(c => c.reply), ['first', 'first', 'first', 'second'])
  assert.equal(calls[0].call_ref, calls[2].call_ref)
  assert.notEqual(calls[0].call_ref, calls[3].call_ref)
  assert.equal(history.view(id).pending, 0)
})

test('double taps and changing the driver during inference cannot duplicate or redirect a turn', async () => {
  const { history, reopen } = fixture()
  const promise = history.send(bot, thread, async () => 'reply')
  assert.equal(history.choose(id), false)
  assert.equal(await history.send(bot, thread, async () => 'duplicate'), false)
  assert.ok(await promise)
  const view = history.view(id)
  const live = { bot, messages: view.messages }
  assert.equal(history.view(id, live).messages.length, live.messages.length)
  history.choose(id)
  assert.equal(reopen().view(id).model, undefined)
  assert.equal(reopen().view(id).pending, 1)
})

test('a failed inference keeps the draft and an erased history cannot be resurrected by a late response', async () => {
  const { history, values, reopen } = fixture()
  assert.equal(await history.send(bot, thread, async () => { throw Error('private detail') }), false)
  assert.equal(reopen().view(id).draft, 'question')
  assert.equal(history.view(id).pending, 0)
  const promise = history.send(bot, thread, async () => 'late')
  history.dispose()
  values.clear()
  assert.equal(await promise, false)
  assert.equal(values.size, 0)
})

test('failed durable pinning never submits an import and damaged storage is not overwritten', async () => {
  const { history, values, storage, reopen } = fixture()
  await history.send(bot, thread, async () => 'ok')
  storage.setItem = () => { throw Error() }
  let called = false
  await history.sync(id, { node: 'a', current: () => true, rpc: async () => { called = true }, refresh: async () => {} })
  assert.equal(called, false)
  assert.equal(history.needsSync(id), false)
  const key = [...values.keys()].find(k => k.endsWith('bot:' + id))!
  values.set(key, '{')
  const damaged = reopen()
  assert.equal(damaged.choose(id, model), false)
  assert.equal(values.get(key), '{')
})

test('automatic routing follows availability only between turns and never sends the same draft to a different service', async () => {
  const { history, reopen } = fixture()
  history.draft(id, '')
  history.choose(id, model, 'auto')
  assert.equal(phoneReplies(history.view(id), true), false)
  assert.equal(phoneReplies(history.view(id), false), true)
  history.draft(id, 'offline')
  assert.equal(phoneReplies(reopen().view(id), true), true)
  await history.send(bot, thread, async () => 'response')
  assert.equal(phoneReplies(history.view(id), true), true)
  await history.sync(id, {
    node: 'one', current: () => true, rpc: async (_, pair) => ({ ...pair, stored: true }), refresh: async () => {},
  })
  assert.equal(phoneReplies(history.view(id), true), false)
  history.clearModels()
  assert.equal(phoneReplies(reopen().view(id), false), false)
})

test('when storage fills up, save the completed reply again without running the model twice', async () => {
  const { history, storage, reopen } = fixture()
  const write = storage.setItem
  storage.setItem = () => { throw Error() }
  await history.send(bot, thread, async () => 'retain me')
  assert.equal(history.view(id).unsaved, true)
  assert.equal(history.view(id).messages.at(-1)?.content, 'retain me')
  assert.equal(await history.send(bot, thread, async () => assert.fail()), false)
  storage.setItem = write
  assert.equal(history.saveReply(id), true)
  assert.equal(reopen().view(id).pending, 1)
  assert.equal(reopen().view(id).draft, '')
})

test('selecting Node disables fallback without losing a pending pair when a lagging node omits this bot', async () => {
  const { history, reopen } = fixture()
  await history.send(bot, thread, async () => 'reply')
  history.choose(id)
  const other = { ...bot, bot_id: 'another' }
  history.remember([other])
  assert.deepEqual(reopen().list([other]).map(b => b.bot_id), ['another', id])
  assert.equal(phoneReplies(history.view(id), false), false)
  assert.equal(history.view(id).pending, 1)
})

test('a replicated receipt settles a lost acknowledgement without reimporting or duplicating redacted messages', async () => {
  const { history } = fixture()
  await history.send(bot, thread, async () => 'answer')
  const messages = history.view(id).messages.map(m => ({ ...m, content: 'redacted' }))
  assert.equal(history.view(id, { bot, messages }).messages.length, messages.length)
  const link: PhoneLink = {
    node: 'a', current: () => true, rpc: async () => { throw Error() }, refresh: async () => {},
  }
  await history.sync(id, link)
  const methods: string[] = []
  await history.sync(id, {
    ...link, node: 'b', rpc: async (method, pair) => {
      methods.push(method)
      return { ...pair, stored: true }
    },
  })
  assert.deepEqual(methods, ['bot_import_status'])
  assert.equal(history.view(id).pending, 0)
})

test('switching identities while loading credentials invalidates the outgoing request', async () => {
  const { history } = fixture()
  let allowed = true
  const sent = history.send(bot, thread, async (_, __, current) => {
    await Promise.resolve()
    allowed = current()
    return 'late'
  })
  history.dispose()
  assert.equal(await sent, false)
  assert.equal(allowed, false)
})

test('node chat draft survives disconnect in auto mode, requires confirmation before sending on phone, and never resurrects after sync', async () => {
  const { history, reopen } = fixture()
  history.draft(id, '')
  history.choose(id, model, 'auto')
  assert.equal(replyModeOf(history.view(id)), 'auto')
  assert.equal(phoneReplies(history.view(id), true), false)

  // Typed while connected on node.
  history.draft(id, 'typed on node', activeDraftTarget(history.view(id), true))
  assert.equal(history.view(id).draft, 'typed on node')
  assert.deepEqual(history.view(id).draftTarget, { kind: 'node' })
  assert.equal(phoneReplies(history.view(id), true), false)
  assert.equal(draftNeedsConfirmation(history.view(id), true), false)

  // Node disconnects: draft stays visible, active target switches to phone, confirmation is required.
  const afterDisconnect = reopen().view(id)
  assert.equal(afterDisconnect.draft, 'typed on node')
  assert.equal(phoneReplies(afterDisconnect, false), true)
  assert.equal(draftNeedsConfirmation(afterDisconnect, false), true)

  // Unconfirmed send on phone is blocked (no accidental sending to a changed recipient).
  let sentCount = 0
  assert.equal(await history.send(bot, thread, async () => { sentCount++; return 'nope' }), false)
  assert.equal(sentCount, 0)
  assert.equal(history.view(id).draft, 'typed on node')

  // Editing existing draft before confirming keeps the original target locked.
  history.draft(id, 'typed on node edited', activeDraftTarget(history.view(id), false))
  assert.equal(draftNeedsConfirmation(history.view(id), false), true)

  // Explicit confirmation adopts phone target, sends once, clears draft, and does not resurrect after sync.
  assert.equal(history.confirmDraftTarget(id, activeDraftTarget(history.view(id), false)), true)
  assert.equal(draftNeedsConfirmation(history.view(id), false), false)
  assert.equal(await history.send(bot, thread, async () => { sentCount++; return 'phone reply' }), true)
  assert.equal(sentCount, 1)
  assert.equal(reopen().view(id).draft, '')
  assert.equal(reopen().view(id).draftTarget, undefined)

  await history.sync(id, {
    node: 'one', current: () => true, rpc: async (_, pair) => ({ ...pair, stored: true }), refresh: async () => {},
  })
  const synced = reopen().view(id)
  assert.equal(synced.pending, 0)
  assert.equal(synced.draft, '')
  assert.equal(phoneReplies(synced, true), false)
})

test('switching providers or phone models preserves draft text, requires confirmation, and isolates identities', async () => {
  const { history, reopen } = fixture()
  assert.equal(replyModeOf(history.view(id)), 'phone')
  assert.equal(history.view(id).draft, 'question')

  // Switch from phone to node: draft stays visible and requires confirmation before sending to node.
  assert.equal(history.choose(id), true)
  assert.equal(replyModeOf(history.view(id)), 'node')
  assert.equal(history.view(id).draft, 'question')
  assert.equal(draftNeedsConfirmation(history.view(id), true), true)

  // Switch to a different phone model: still requires confirmation.
  const otherModel = { apiBaseUrl: 'https://other.invalid/v1', apiModel: 'other-model' }
  assert.equal(history.choose(id, otherModel, 'phone'), true)
  assert.equal(draftNeedsConfirmation(history.view(id), true), true)
  assert.equal(await history.send(bot, thread, async () => 'blocked'), false)

  // Other network, device, or bot never sees this draft.
  assert.equal(reopen('two', 'phone').view(id).draft, '')
  assert.equal(reopen('one', 'tablet').view(id).draft, '')
  assert.equal(reopen().view('bot-2').draft, '')

  // Clearing draft resets target so fresh text targets the current provider without confirmation.
  history.draft(id, '')
  assert.equal(history.view(id).draftTarget, undefined)
  history.draft(id, 'fresh', activeDraftTarget(history.view(id), true))
  assert.equal(draftNeedsConfirmation(history.view(id), true), false)
})

test('switching to node while phone sync is pending preserves queued pairs and issuer constraints when continuing on phone', async () => {
  const { history, reopen } = fixture()
  assert.equal(await history.send(bot, thread, async () => 'first reply'), true)
  // First sync attempt pins issuer = 'node-a' then fails before import completes.
  await history.sync(id, {
    node: 'node-a',
    current: () => true,
    rpc: async () => { throw Error('lost response') },
    refresh: async () => {},
  })
  assert.equal(reopen().view(id).pending, 1)

  // User switches to node mode while pending sync remains.
  assert.equal(history.choose(id), true)
  assert.equal(replyModeOf(history.view(id)), 'node')
  assert.equal(reopen().view(id).pending, 1)

  // User chooses to continue on phone: queued pair and original issuer constraint remain intact.
  assert.equal(history.choose(id, model, 'phone'), true)
  assert.equal(replyModeOf(history.view(id)), 'phone')
  history.draft(id, 'follow-up', activeDraftTarget(history.view(id), true))
  assert.equal(await history.send(bot, thread, async () => 'second reply'), true)
  assert.equal(reopen().view(id).pending, 2)

  // A different node ('node-b') still cannot re-import the pair pinned to 'node-a'.
  const methodsOnB: string[] = []
  await reopen().sync(id, {
    node: 'node-b',
    current: () => true,
    rpc: async (method, params) => {
      methodsOnB.push(method)
      return { ...params, stored: false }
    },
    refresh: async () => {},
  })
  assert.deepEqual(methodsOnB, ['bot_import_status'])
  assert.equal(reopen().view(id).pending, 2)
})

test('automatic routing respects known capabilities and a failed last turn without replaying the prompt', () => {
  const { history } = fixture()
  history.choose(id, model, 'auto')
  history.clearDraft(id)
  const local = { device_id: 'local', name: 'local', local: true, online: true, revoked: false, max_seq: 1, head_hash: '' }
  const peer = { ...local, device_id: 'peer', local: false, capabilities: { execution: ['antigravity'] } }
  assert.ok(nodeCanReply(true, [local], bot.agent))
  const disabled = { ...local, capabilities: { execution: [] } }
  assert.ok(!nodeCanReply(true, [disabled, { ...peer, online: false }], bot.agent))
  assert.ok(nodeCanReply(true, [disabled, peer], bot.agent))
  const failed = history.view(id, { bot, messages: thread.messages.slice(0, 3) })
  assert.ok(phoneReplies(failed, true))
  assert.equal(failed.draft, '')
  assert.equal(failed.pending, 0)
  assert.ok(!phoneReplies(history.view(id, thread), true))
})

test('ticket and chat drafts survive independently and a failed handoff keeps the chat editable', () => {
  const { history, reopen, storage } = fixture()
  assert.ok(history.saveTicketDraft(id, 'build'))
  assert.equal(reopen().view(id).ticketDraft, 'build')
  assert.equal(reopen('two').view(id).ticketDraft, '')
  storage.setItem = () => { throw Error() }
  assert.equal(history.clearDraft(id), false)
  assert.equal(reopen().view(id).draft, 'question')
})

test('malformed disposable cache never hides the queued reply or blocks edits', async () => {
  const { values, history, reopen } = fixture()
  await history.send(bot, thread, async () => 'keep this')
  const key = [...values.keys()].find(key => key.endsWith('recent:' + id))!
  values.set(key, '{')
  const restored = reopen()
  assert.equal(restored.view(id).messages.at(-1)?.content, 'keep this')
  restored.draft(id, 'still editable')
  assert.equal(reopen().view(id).draft, 'still editable')
  assert.equal(reopen().view(id).pending, 1)
})

test('the draft does not rewrite the timeline, and fresh drafts stay usable at quota', () => {
  const { values, history, storage } = fixture()
  history.clearDraft(id)
  assert.ok(![...values.entries()].find(([k]) => k.endsWith('bot:' + id))![1].includes('private report'))
  storage.setItem = () => { throw Error() }
  history.draft(id, 'new draft', { kind: 'node' })
  assert.equal(history.view(id).draft, 'new draft')
  assert.ok(history.clearDraft(id))
  assert.equal(history.view(id).draft, '')
})

test('reopening a network drops a stale API binding without losing its draft or completed turn', async () => {
  const { history, reopen } = fixture()
  await history.send(bot, thread, async () => 'on this phone')
  history.draft(id, 'continue')
  history.clearModels(model)
  assert.equal(history.view(id).model?.apiModel, model.apiModel)
  history.clearModels({ ...model, apiBaseUrl: 'https://different.invalid/v1' })
  const restored = reopen().view(id)
  assert.equal(restored.model, undefined)
  assert.equal(restored.pending, 1)
  assert.equal(restored.draft, 'continue')
  assert.ok(draftNeedsConfirmation(restored, true))
})

test('an exact receipt for a turn older than the newest page unblocks later imports', async () => {
  const { history, reopen } = fixture()
  await history.send(bot, thread, async () => 'already stored')
  await history.sync(id, {
    node: 'a', current: () => true, rpc: async () => { throw Error('lost ack') }, refresh: async () => {},
  })
  const restored = reopen()
  restored.draft(id, 'follow-up')
  await restored.send(bot, thread, async () => 'next')
  const calls: string[] = []
  await restored.sync(id, {
    node: 'a', current: () => true,
    rpc: async (method, payload) => {
      calls.push(method + ' ' + payload.reply)
      return { ...payload, stored: true }
    },
    refresh: async () => restored.remember([bot], { ...thread, next_before: 'older-page' }),
  })
  assert.deepEqual(calls, ['bot_import_status already stored', 'bot_import_turn next'])
  assert.equal(reopen().view(id).pending, 0)
})

test('a stale replica cannot overwrite a fresher cached snapshot, downgrade bot revision, or drop a bot with cached history', () => {
  const { reopen } = fixture()
  const history = reopen('net-replica', 'phone-replica')
  const botV2: BotProfile = { ...bot, name: '新名称', revision: 'two', revision_order: '2', updated_at_ms: 3000 }
  const bot2: BotProfile = { ...bot, bot_id: 'bot-2', name: '第二助手', call_ref: 'create-2', updated_at_ms: 2500 }
  const threadV2: BotThread = {
    bot: botV2,
    messages: [
      { role: 'user', content: 'first', message_id: 'm1', created_at_ms: 1000, proposals: [] },
      { role: 'assistant', content: 'second', message_id: 'm2', created_at_ms: 2000, proposals: [] },
      { role: 'assistant', content: 'third', message_id: 'm3', created_at_ms: 3000, proposals: [] },
    ],
  }
  const thread2: BotThread = {
    bot: bot2,
    messages: [{ role: 'assistant', content: 'saved on bot 2', message_id: 'b2-1', created_at_ms: 2500, proposals: [] }],
  }
  history.remember([botV2, bot2], threadV2)
  history.remember([botV2, bot2], thread2)

  // Lagging replica returns older profile, empty messages, and omits bot2.
  const botV1: BotProfile = { ...bot, name: '旧名称', revision: 'one', revision_order: '1', updated_at_ms: 1000 }
  history.remember([botV1], { bot: botV1, messages: [] })
  history.remember([botV1], { bot: botV1, messages: threadV2.messages.slice(0, 1) })

  const restored = reopen('net-replica', 'phone-replica')
  const view1 = restored.view(bot.bot_id)
  assert.equal(view1.bot?.name, '新名称')
  assert.equal(view1.bot?.revision_order, '2')
  assert.deepEqual(view1.messages.map(m => m.message_id), ['m1', 'm2', 'm3'])
  assert.deepEqual(restored.list([botV1]).map(b => b.bot_id), [bot.bot_id, bot2.bot_id])
  assert.equal(restored.list([botV1])[0].name, '新名称')

  // A genuinely newer turn advances the cached snapshot normally.
  const botV3: BotProfile = { ...botV2, revision: 'three', revision_order: '3', updated_at_ms: 4000 }
  const threadV3: BotThread = {
    bot: botV3,
    messages: [...threadV2.messages, { role: 'assistant', content: 'fourth', message_id: 'm4', created_at_ms: 4000, proposals: [] }],
  }
  restored.remember([botV3, bot2], threadV3)
  assert.deepEqual(reopen('net-replica', 'phone-replica').view(bot.bot_id).messages.map(m => m.message_id), ['m1', 'm2', 'm3', 'm4'])
})

test('opening the bot list skips mass synchronous loading of recent snapshots and loads recent messages lazily per visible bot', () => {
  const values = new Map<string, string>()
  const recentReads: string[] = []
  const storage = {
    getItem(key: string) {
      if (key.includes(':recent:')) recentReads.push(key)
      return values.get(key) ?? null
    },
    setItem(key: string, value: string) {
      values.set(key, value)
    },
  }
  const writer = new PhoneHistory(storage, 'net-lazy', 'phone-lazy')
  const bots = Array.from({ length: 5 }, (_, index): BotProfile => ({
    ...bot,
    bot_id: `bot-${index}`,
    name: `Bot ${index}`,
    call_ref: `create-${index}`,
    updated_at_ms: 1000 + index * 100,
  }))
  for (const item of bots) {
    writer.remember(bots, {
      bot: item,
      messages: [{ role: 'assistant', content: `reply-${item.bot_id}`, message_id: `msg-${item.bot_id}`, created_at_ms: item.updated_at_ms + 99, proposals: [] }],
    })
  }
  writer.choose('bot-0', model, 'auto')

  // Reopen on startup: list, clearModels, needsSync, and lastActivity must NOT synchronously load recent:* for every bot.
  recentReads.length = 0
  const startup = new PhoneHistory(storage, 'net-lazy', 'phone-lazy')
  const listed = startup.list([])
  assert.equal(listed.length, 5)
  startup.clearModels(model)
  for (const item of listed) {
    startup.needsSync(item.bot_id)
    assert.equal(startup.lastActivity(item.bot_id), bots.find(b => b.bot_id === item.bot_id)!.updated_at_ms + 99)
  }
  assert.equal(recentReads.length, 0, 'startup list inspection must not mass-read recent:* snapshots')

  assert.equal(startup.modelFor('bot-0')?.apiModel, model.apiModel)
  assert.equal(recentReads.length, 0)

  // Viewing a single cached bot while offline loads ONLY that bot's recent snapshot on demand.
  const cachedView = startup.view('bot-2')
  assert.equal(cachedView.messages.at(-1)?.content, 'reply-bot-2')
  assert.equal(recentReads.length, 1)
  assert.ok(recentReads[0].endsWith(':recent:bot-2'))
  assert.equal(startup.view('bot-2', { bot: bots[2], messages: [] }).messages.at(-1)?.content, 'reply-bot-2')
})

test('a lagging sliding window retains the last saved turns in the open chat, phone prompt and next startup', async () => {
  const { history, reopen } = fixture()
  const turns = Array.from({ length: 26 }, (_, i) => ({
    role: i % 2 ? 'assistant' as const : 'user' as const, content: 'turn ' + i, message_id: 'turn-' + i,
    created_at_ms: 100 - i, proposals: [], call_ref: null,
  }))
  history.remember([bot], { bot, messages: turns.slice(2) })
  const older = { bot, messages: turns.slice(0, 24) }
  const phone = reopen()
  assert.deepEqual(phone.view(id, older).messages, turns)
  phone.remember([bot], older)
  assert.deepEqual(reopen().view(id).messages, turns.slice(2))
  let last = ''
  assert.ok(await phone.send(bot, older, async (_, context) => {
    last = context.at(-2)?.content ?? ''
    return 'done'
  }))
  assert.equal(last, 'turn 25')
})

test('an older error cannot erase a subsequent conversation or revive fallback', () => {
  const { history, reopen } = fixture()
  history.choose(id, model, 'auto')
  history.clearDraft(id)
  const turns = [thread.messages[0], thread.messages[2],
    { ...thread.messages[0], message_id: 'next-question' },
    { ...thread.messages[1], message_id: 'next-reply' }]
  history.remember([bot], { bot, messages: turns })
  const lagging = { bot, messages: turns.slice(0, 2) }
  const view = history.view(id, lagging)
  assert.equal(view.messages.at(-1)?.message_id, 'next-reply')
  assert.equal(phoneReplies(view, true), false)
  history.remember([bot], lagging)
  assert.equal(reopen().view(id).messages.at(-1)?.message_id, 'next-reply')
})
