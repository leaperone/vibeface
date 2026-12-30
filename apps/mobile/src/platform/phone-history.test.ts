import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotProfile, BotThread } from '@vibeface/client/bots.ts'
import { PhoneHistory, phoneReplies, type PhoneLink } from '../features/bots/phone-history.ts'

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
