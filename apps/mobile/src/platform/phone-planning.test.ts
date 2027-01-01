import assert from 'node:assert/strict'
import test from 'node:test'
import type { ChatMessage } from '@vibeface/client/assistant-chat.ts'
import type { BotProfile, BotThread } from '@vibeface/client/bots.ts'
import { PhoneHistory, type PhoneLink, type PhoneModel } from '@vibeface/client/bot-history.ts'

const bot: BotProfile = {
  bot_id: 'bot-1',
  name: 'PlannerBot',
  agent: 'codex',
  revision: 'r1',
  revision_order: '1',
  instructions: 'Keep briefs clear and structured',
  project: 'vibeface',
  memory: 'Prefer concise Chinese',
  cwd: '/fixture/private-workspace',
  call_ref: 'create-1',
  updated_at_ms: 100,
}

const thread: BotThread = {
  bot,
  messages: [
    { role: 'user', content: 'failed question', message_id: 'm0', created_at_ms: 1, proposals: [] },
    { role: 'error', content: 'private error detail', message_id: 'm1', created_at_ms: 2, proposals: [] },
    { role: 'user', content: 'We need offline planning for drafts', message_id: 'm2', created_at_ms: 3, proposals: [] },
    { role: 'assistant', content: 'Let us keep briefs concise and editable', message_id: 'm3', created_at_ms: 4, proposals: [] },
    { role: 'assistant', content: 'private ticket report /fixture/report', message_id: 'report-4', created_at_ms: 5, proposals: [] },
  ],
}

const modelWithSecret = {
  apiBaseUrl: 'https://example.invalid/v1',
  apiModel: 'planner-model',
  apiKey: 'fixture-secret-never-sent',
}

const id = bot.bot_id

function fixture() {
  const values = new Map<string, string>()
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value)
    },
  }
  const reopen = (network = 'net-1', device = 'phone-1') => new PhoneHistory(storage, network, device)
  const history = reopen()
  history.remember([bot], thread)
  history.choose(id, modelWithSecret)
  history.draft(id, 'normal chat draft')
  history.saveTicketDraft(id, 'Refactor offline planning flow')
  return { history, reopen, values, storage }
}

test('plan builds safe planning-only context, persists brief in ticketDraft, and leaves chat and sync untouched', async () => {
  const { history, reopen, values } = fixture()
  let seenModel: PhoneModel | undefined
  let seenContext: ChatMessage[] = []
  let inferCalls = 0
  const brief = '背景：离线草稿规划\n任务：整理离线规划工作简报\n验收标准：纯文本可编辑，不触发派发。'

  const ok = await history.plan(bot, null, async (model, context, current) => {
    inferCalls++
    seenModel = model
    seenContext = context
    assert.equal(current(), true)
    // While planning is busy, direct chat history must not gain a synthetic sending message.
    const during = history.view(id)
    assert.equal(during.busy, true)
    assert.equal(during.messages.some(m => m.message_id.startsWith('sending-')), false)
    return `  ${brief}  \n`
  })

  assert.equal(ok, true)
  assert.equal(inferCalls, 1)
  assert.deepEqual(seenModel, { apiBaseUrl: modelWithSecret.apiBaseUrl, apiModel: modelWithSecret.apiModel })
  assert.equal(seenContext[0]?.role, 'system')
  assert.match(seenContext[0]!.content, /离线规划/)
  assert.match(seenContext[0]!.content, /背景上下文/)
  assert.match(seenContext[0]!.content, /验收标准/)
  assert.match(seenContext[0]!.content, /不能执行工具/)
  assert.match(seenContext[0]!.content, /不得声称已执行/)
  assert.equal(seenContext.at(-1)?.role, 'user')
  assert.equal(seenContext.at(-1)?.content, 'Refactor offline planning flow')

  const serialized = JSON.stringify(seenContext)
  for (const expected of ['PlannerBot', 'Keep briefs clear and structured', 'Prefer concise Chinese', 'vibeface', 'We need offline planning for drafts', 'Let us keep briefs concise and editable']) {
    assert.ok(serialized.includes(expected), `expected context to include ${expected}`)
  }
  assert.doesNotMatch(serialized, /private-workspace|private error|private ticket report|failed question|fixture-secret|apiBaseUrl/)

  const after = reopen().view(id)
  assert.equal(after.ticketDraft, brief)
  assert.equal(after.draft, 'normal chat draft')
  assert.equal(after.pending, 0)
  assert.equal(after.busy, false)
  assert.equal(after.error, undefined)
  assert.equal(after.messages.length, thread.messages.length)
  assert.equal(history.needsSync(id), false)
  assert.ok(!JSON.stringify([...values.values()]).includes(modelWithSecret.apiKey))

  // Reconnect sync must not invoke any write RPC or trigger a second model call.
  let rpcCalls = 0
  const link: PhoneLink = {
    node: 'node-a',
    current: () => true,
    rpc: async () => {
      rpcCalls++
      return { stored: true }
    },
    refresh: async () => {},
  }
  await history.sync(id, link)
  assert.equal(rpcCalls, 0)
  assert.equal(inferCalls, 1)

  // Isolation across networks, devices, and bots.
  assert.equal(reopen('net-2', 'phone-1').view(id).ticketDraft, '')
  assert.equal(reopen('net-1', 'tablet-1').view(id).ticketDraft, '')
  assert.equal(reopen().view('bot-2').ticketDraft, '')
})

test('plan rejects missing model, empty draft, oversize draft, and corrupt storage without calling infer', async () => {
  const { history, values, reopen } = fixture()
  let calls = 0
  const infer = async () => {
    calls++
    return 'should not run'
  }

  // Empty / whitespace-only ticketDraft
  history.saveTicketDraft(id, '   \n\t  ')
  assert.equal(await history.plan(bot, thread, infer), false)
  assert.equal(calls, 0)

  // Oversize ticketDraft
  const hugeDraft = 'x'.repeat(32769)
  history.saveTicketDraft(id, hugeDraft)
  assert.equal(await history.plan(bot, thread, infer), false)
  assert.equal(calls, 0)
  assert.equal(history.view(id).ticketDraft, hugeDraft)
  assert.ok(history.view(id).error)

  // Missing model on this bot
  history.saveTicketDraft(id, 'valid task')
  history.choose(id)
  assert.equal(await history.plan(bot, thread, infer), false)
  assert.equal(calls, 0)
  assert.equal(history.view(id).ticketDraft, 'valid task')

  // Corrupt storage is never overwritten
  const key = [...values.keys()].find(k => k.endsWith('bot:' + id))!
  values.set(key, '{bad json')
  const damaged = reopen()
  assert.equal(await damaged.plan(bot, thread, infer), false)
  assert.equal(calls, 0)
  assert.equal(values.get(key), '{bad json')
})

test('plan shares busy protection with send and choose, without blocking other bots', async () => {
  const { history } = fixture()
  const bot2: BotProfile = { ...bot, bot_id: 'bot-2', name: 'OtherBot', call_ref: 'create-2' }
  history.choose(bot2.bot_id, modelWithSecret)
  history.saveTicketDraft(bot2.bot_id, 'Other bot task')

  let resolvePlan!: (value: string) => void
  const first = history.plan(bot, thread, () => new Promise<string>(resolve => { resolvePlan = resolve }))

  assert.equal(history.view(id).busy, true)
  assert.equal(history.choose(id), false)
  assert.equal(await history.plan(bot, thread, async () => assert.fail('duplicate plan')), false)
  assert.equal(await history.send(bot, thread, async () => assert.fail('concurrent send')), false)

  // Independent bot can still plan concurrently.
  assert.equal(await history.plan(bot2, null, async () => 'Bot 2 brief'), true)
  assert.equal(history.view(bot2.bot_id).ticketDraft, 'Bot 2 brief')

  resolvePlan('Bot 1 brief')
  assert.equal(await first, true)
  assert.equal(history.view(id).ticketDraft, 'Bot 1 brief')
  assert.equal(history.view(id).busy, false)

  // While send is busy, plan is blocked.
  let resolveSend!: (value: string) => void
  const sending = history.send(bot, thread, () => new Promise<string>(resolve => { resolveSend = resolve }))
  assert.equal(await history.plan(bot, thread, async () => assert.fail('plan during send')), false)
  resolveSend('chat reply')
  assert.equal(await sending, true)
})

test('plan preserves draft and exposes generic safe errors on inference failure, empty reply, oversize reply, and storage error', async () => {
  const { history, storage, reopen } = fixture()

  // Inference throws with sensitive details
  assert.equal(
    await history.plan(bot, thread, async () => {
      throw Error('HTTP 500 fixture-secret-never-sent https://internal.invalid/v1 /fixture')
    }),
    false,
  )
  assert.equal(reopen().view(id).ticketDraft, 'Refactor offline planning flow')
  const failError = history.view(id).error ?? ''
  assert.ok(failError.length > 0)
  assert.doesNotMatch(failError, /fixture-secret|internal\.invalid|fixture|HTTP 500/)

  // Whitespace-only reply
  assert.equal(await history.plan(bot, thread, async () => '   \n  '), false)
  assert.equal(reopen().view(id).ticketDraft, 'Refactor offline planning flow')
  assert.ok(history.view(id).error)

  // Oversize output (> 32768 UTF-8 bytes)
  assert.equal(await history.plan(bot, thread, async () => 'a'.repeat(32769)), false)
  assert.equal(reopen().view(id).ticketDraft, 'Refactor offline planning flow')
  assert.ok(history.view(id).error)

  // Storage failure preserves persisted draft
  const originalSetItem = storage.setItem
  storage.setItem = () => {
    throw Error('QuotaExceededError')
  }
  assert.equal(await history.plan(bot, thread, async () => 'Generated brief'), false)
  storage.setItem = originalSetItem
  assert.equal(reopen().view(id).ticketDraft, 'Refactor offline planning flow')
  assert.ok(history.view(id).error)
})

test('plan never overwrites ticketDraft when draft changes, model clears/changes, or session is erased in flight', async () => {
  // 1. Draft edited during planning
  {
    const { history, reopen } = fixture()
    let release!: (value: string) => void
    let currentAfterEdit = true
    const pending = history.plan(bot, thread, async (_, __, current) => {
      const value = await new Promise<string>(resolve => { release = resolve })
      currentAfterEdit = current()
      return value
    })
    history.saveTicketDraft(id, 'User manually updated draft')
    release('Stale generated brief')
    assert.equal(await pending, false)
    assert.equal(currentAfterEdit, false)
    assert.equal(reopen().view(id).ticketDraft, 'User manually updated draft')
  }

  // 2. Provider/model cleared or invalidated during planning
  {
    const { history, reopen } = fixture()
    let release!: (value: string) => void
    let currentAfterClear = true
    const pending = history.plan(bot, thread, async (_, __, current) => {
      const value = await new Promise<string>(resolve => { release = resolve })
      currentAfterClear = current()
      return value
    })
    history.clearModels({ apiBaseUrl: 'https://other.invalid/v1', apiModel: 'other-model' })
    release('Stale brief for removed model')
    assert.equal(await pending, false)
    assert.equal(currentAfterClear, false)
    assert.equal(reopen().view(id).ticketDraft, 'Refactor offline planning flow')
  }

  // 3. Session disposed/erased during planning
  {
    const { history, values } = fixture()
    let release!: (value: string) => void
    let currentAfterDispose = true
    const pending = history.plan(bot, thread, async (_, __, current) => {
      const value = await new Promise<string>(resolve => { release = resolve })
      currentAfterDispose = current()
      return value
    })
    history.dispose()
    values.clear()
    release('Late brief after erase')
    assert.equal(await pending, false)
    assert.equal(currentAfterDispose, false)
    assert.equal(values.size, 0)
  }
})

test('regular phone.send remains text-only and does not alter ticketDraft', async () => {
  const { history, reopen } = fixture()
  let systemPrompt = ''
  const jsonReply = '{"tickets":[{"title":"plain text only"}]}'
  assert.equal(
    await history.send(bot, thread, async (_, context) => {
      systemPrompt = context[0]?.content ?? ''
      return jsonReply
    }),
    true,
  )
  assert.match(systemPrompt, /当前仅可聊天/)
  const view = reopen().view(id)
  assert.equal(view.ticketDraft, 'Refactor offline planning flow')
  assert.equal(view.pending, 1)
  assert.equal(view.messages.at(-1)?.content, jsonReply)
  assert.deepEqual(view.messages.at(-1)?.proposals, [])
})
