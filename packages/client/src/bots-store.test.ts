import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotProfile, BotThread } from './bots.ts'
import { createBotsStore, proposalDraftForReview, type BotsTransport } from './bots-store.ts'
import type { ChangedEvent } from './lib/progress.ts'
import type { TicketSummary } from './tickets.ts'

interface Deferred<T> {
  promise: Promise<T>
  resolve(value: T): void
  reject(error: unknown): void
}

function deferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function makeBot(id: string, overrides: Partial<BotProfile> = {}): BotProfile {
  return {
    call_ref: `created-${id}`,
    bot_id: id,
    name: `Bot ${id}`,
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
    revision: 'r1',
    revision_order: overrides.revision ?? 'r1',
    updated_at_ms: 1000,
    ...overrides,
  }
}

function makeTicket(overrides: Partial<TicketSummary> = {}): TicketSummary {
  return {
    ticket_id: `tkt-${'b'.repeat(64)}`,
    call_ref: 'tkt-ref-1',
    title: '部署检查',
    target_node: 'node-1',
    dispatcher: 'client-1',
    agent: 'codex',
    model: null,
    cwd: '/work',
    state: 'open',
    outcome: null,
    failure_reason: null,
    cancel_reason: null,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    finished_at_ms: null,
    ...overrides,
  }
}

function createFakeTransport(
  networkId: string,
  handler: (method: string, params: Record<string, unknown>) => Promise<unknown>,
  generation = 1,
) {
  let current = true
  const listeners = new Set<(event: ChangedEvent) => void>()
  const calls: Array<{ method: string; params: Record<string, unknown> }> = []
  const transport: BotsTransport = {
    networkId,
    nodeId: 'node-1',
    generation,
    isCurrent: () => current,
    rpc: async (method, params) => {
      calls.push({ method, params })
      return handler(method, params)
    },
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
  }
  return {
    transport,
    calls,
    emit(event: ChangedEvent) {
      for (const listener of listeners) listener(event)
    },
    invalidate() {
      current = false
    },
  }
}

async function flush() {
  await new Promise((resolve) => setTimeout(resolve, 15))
}

test('network switch clears prior network data and isolates per-bot drafts', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const botA1 = makeBot('bot-a1', { name: '网络A助手1' })
  const botA2 = makeBot('bot-a2', { name: '网络A助手2' })
  const botB1 = makeBot('bot-b1', { name: '网络B助手1' })

  const netA = createFakeTransport('net-a', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [botA1, botA2] }
    if (method === 'bot_get') {
      const bot = params.bot_id === 'bot-a2' ? botA2 : botA1
      return { bot, messages: [], next_before: null, pending: null }
    }
    throw new Error(`unexpected ${method}`)
  })

  const netB = createFakeTransport('net-b', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [botB1] }
    if (method === 'bot_get') return { bot: botB1, messages: [], next_before: null, pending: null }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(netA.transport)
  await flush()

  assert.deepEqual(
    store.getState().bots.map((b) => b.bot_id),
    ['bot-a1', 'bot-a2'],
  )
  store.setDraftText('bot-a1', '网络A草稿1')
  store.setDraftText('bot-a2', '网络A草稿2')
  assert.equal(store.getState().composers['bot-a1']?.text, '网络A草稿1')
  assert.equal(store.getState().composers['bot-a2']?.text, '网络A草稿2')

  // Switch to network B: prior network bots/threads/drafts must disappear immediately.
  store.setTransport(netB.transport)
  assert.deepEqual(store.getState().bots, [])
  assert.equal(store.getState().composers['bot-a1'], undefined)
  await flush()
  assert.deepEqual(
    store.getState().bots.map((b) => b.bot_id),
    ['bot-b1'],
  )
  store.setDraftText('bot-b1', '网络B草稿')

  // Switching back to network A restores A's isolated drafts without leaking B's data.
  store.setTransport(netA.transport)
  assert.equal(store.getState().composers['bot-b1'], undefined)
  assert.equal(store.getState().composers['bot-a1']?.text, '网络A草稿1')
  assert.equal(store.getState().composers['bot-a2']?.text, '网络A草稿2')
  store.dispose()
})

test('an unreadable receipt survives disconnect and is reconciled without sending twice', async () => {
  let next = 0
  const store = createBotsStore({ callRefFactory: () => 'send-' + (++next) })
  const bot = makeBot('bot-receipt')
  let received = false
  let visible = false
  const fake = createFakeTransport('network', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_send') {
      received = true
      return { bot }
    }
    assert.equal(method, 'bot_get')
    const messages = received && visible
      ? [{ message_id: 'turn', call_ref: 'send-1', content: 'first', role: 'user', created_at_ms: 1, proposals: [] }]
      : []
    return { bot, messages, next_before: null, pending: null }
  })
  try {
    store.setTransport(fake.transport)
    await flush()
    store.setDraftText(bot.bot_id, 'first')
    await store.sendMessage(bot.bot_id)
    const composer = () => store.getState().composers[bot.bot_id]
    assert.equal(composer()?.uncertain, true)
    assert.equal(composer()?.pendingCallRef, 'send-1')
    store.setTransport(null)
    store.setTransport(fake.transport)
    await flush()
    assert.equal(composer()?.pendingCallRef, 'send-1')
    await store.sendMessage(bot.bot_id)
    assert.equal(fake.calls.filter(c => c.method === 'bot_send').length, 1)
    visible = true
    await store.refreshThread(bot.bot_id)
    assert.equal(composer()?.uncertain, false)
    assert.equal(composer()?.pendingCallRef, null)
  } finally {
    store.dispose()
  }
})

test('uncertain send locks draft/call_ref against edits & dismiss, blocks blind resend, and reconciles before exact resubmit', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const bot = makeBot('bot-1')
  let failSend = true

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') return { bot, messages: [], next_before: null, pending: null }
    if (method === 'bot_send') {
      if (failSend) throw Object.assign(new Error('设备还没确认结果。先确认原操作的结果，别重复提交。'), {
        code: 'outcome_unknown',
      })
      return {
        bot: { ...bot, updated_at_ms: 2000 },
        messages: [
          {
            message_id: 'msg-u1',
            role: 'user',
            content: String(params.content),
            created_at_ms: 2000,
            proposals: [],
          },
        ],
        next_before: null,
        pending: 'msg-u1',
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  store.setDraftText('bot-1', '检查构建失败')
  store.setDraftIntent('bot-1', 'ticket')
  const first = await store.sendMessage('bot-1')
  assert.equal(first, null)

  // Draft and call_ref are preserved and locked; no automatic retry happened.
  const afterFail = store.getState().composers['bot-1']
  assert.equal(afterFail?.text, '检查构建失败')
  assert.equal(afterFail?.uncertain, true)
  assert.equal(afterFail?.reconciled, false)
  assert.equal(afterFail?.pendingCallRef, 'ref-1')
  assert.equal(fake.calls.filter((c) => c.method === 'bot_send').length, 1)

  // Editing text, changing intent, or dismissing warning MUST NOT alter draft or drop call_ref.
  store.setDraftText('bot-1', '被修改的草稿')
  store.setDraftIntent('bot-1', 'chat')
  store.clearSendError('bot-1')
  assert.equal(store.getState().composers['bot-1']?.text, '检查构建失败')
  assert.equal(store.getState().composers['bot-1']?.intent, 'ticket')
  assert.equal(store.getState().composers['bot-1']?.uncertain, true)
  assert.equal(store.getState().composers['bot-1']?.pendingCallRef, 'ref-1')

  // Blind resubmit before explicit reconciliation MUST be blocked.
  failSend = false
  const blocked = await store.sendMessage('bot-1')
  assert.equal(blocked, null)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_send').length, 1)

  // Explicit reconciliation confirms message is not on server and unlocks exact resubmit.
  const rec = await store.reconcileSend('bot-1')
  assert.equal(rec, 'not_found')
  assert.equal(store.getState().composers['bot-1']?.reconciled, true)

  const second = await store.sendMessage('bot-1')
  assert.ok(second)
  const sendCalls = fake.calls.filter((c) => c.method === 'bot_send')
  assert.equal(sendCalls.length, 2)
  assert.equal(sendCalls[0].params.call_ref, 'ref-1')
  assert.equal(sendCalls[1].params.call_ref, 'ref-1')
  assert.equal(sendCalls[1].params.content, '检查构建失败')
  assert.equal(sendCalls[1].params.intent, 'ticket')
  assert.equal(store.getState().composers['bot-1']?.text, '')
  assert.equal(store.getState().composers['bot-1']?.pendingCallRef, null)
  store.dispose()
})

test('uncertain proposal decision holds exact draft & call_ref, blocks switching/edits/dismiss/double-submit, and reconciles before resubmit', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `prop-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const bot = makeBot('bot-1')
  const originalDraft = {
    title: '原始标题',
    prompt: 'pnpm test',
    cwd: '/work',
    target_node: 'node-1',
    agent: 'codex',
    model: null,
  }
  const initialThread: BotThread = {
    bot,
    messages: [
      {
        message_id: 'm1',
        role: 'assistant',
        content: '提议',
        created_at_ms: 1000,
        proposals: [
          {
            proposal_id: 'p1',
            draft: originalDraft,
            state: 'pending',
            ticket_id: null,
            ticket: null,
          },
        ],
      },
    ],
    next_before: null,
    pending: null,
  }

  let decideDeferred: Deferred<BotThread> | null = null
  let failDecide = true
  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') return initialThread
    if (method === 'bot_decide') {
      if (decideDeferred) {
        const d = decideDeferred
        decideDeferred = null
        return d.promise
      }
      if (failDecide) throw new Error('request timed out')
      return {
        ...initialThread,
        messages: [
          {
            ...initialThread.messages[0],
            proposals: [
              {
                ...initialThread.messages[0].proposals[0],
                state: 'linked',
                ticket_id: makeTicket().ticket_id,
                ticket: makeTicket({ title: String((params.draft as Record<string, unknown>).title) }),
              },
            ],
          },
        ],
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  // Single-flight guard: two concurrent decideProposal calls only send one RPC.
  const pendingDecide = deferred<BotThread>()
  decideDeferred = pendingDecide
  const pA = store.decideProposal('bot-1', 'p1', 'dispatch', originalDraft)
  const pB = store.decideProposal('bot-1', 'p1', 'dispatch', originalDraft)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_decide').length, 1)
  pendingDecide.reject(new Error('request timed out'))
  await Promise.all([pA, pB])

  const key = 'bot-1:p1'
  assert.equal(store.getState().proposalDecisions[key]?.uncertain, true)
  assert.equal(store.getState().proposalDecisions[key]?.reconciled, false)
  assert.equal(store.getState().proposalDecisions[key]?.callRef, 'prop-ref-1')

  // Remounting the card reconstructs a server draft, but the user must see the actual held request.
  const stale = { ...originalDraft, target_node: 'another-computer', cwd: '/other', prompt: 'different' }
  const held = proposalDraftForReview(stale, store.getState().proposalDecisions[key])
  assert.equal(held.target_node, originalDraft.target_node)
  assert.equal(held.cwd, originalDraft.cwd)
  assert.equal(held.prompt, originalDraft.prompt)

  // Dismissing error or switching to dismiss must not drop call_ref or fire RPC.
  store.clearProposalError('bot-1', 'p1')
  assert.equal(store.getState().proposalDecisions[key]?.callRef, 'prop-ref-1')
  assert.equal(await store.decideProposal('bot-1', 'p1', 'dismiss'), null)
  // Blind resubmit before reconcile must be blocked.
  failDecide = false
  assert.equal(await store.decideProposal('bot-1', 'p1', 'dispatch', originalDraft), null)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_decide').length, 1)

  // Reconcile confirms proposal is still pending -> unlocks exact resubmit ignoring any edited draft.
  assert.equal(await store.reconcileProposal('bot-1', 'p1'), 'not_found')
  const resubmitted = await store.decideProposal('bot-1', 'p1', 'dispatch', {
    ...originalDraft,
    title: '篡改后的标题',
  })
  assert.ok(resubmitted)
  const decideCalls = fake.calls.filter((c) => c.method === 'bot_decide')
  assert.equal(decideCalls.length, 2)
  assert.equal(decideCalls[1].params.call_ref, 'prop-ref-1')
  assert.equal((decideCalls[1].params.draft as Record<string, unknown>).title, '原始标题')
  store.dispose()
})

test('uncertain bot_update preserves exact revision/payload/call_ref and reconciles before resubmit or conflict', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `upd-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  let serverBot = makeBot('bot-1', { revision: 'r1', name: '旧名' })
  let failUpdate = true

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [serverBot] }
    if (method === 'bot_get') return { bot: serverBot, messages: [], next_before: null, pending: null }
    if (method === 'bot_update') {
      if (failUpdate) throw new Error('network closed')
      serverBot = {
        ...serverBot,
        name: String(params.name),
        revision: 'r2',
        updated_at_ms: 2000,
      }
      return serverBot
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  const first = await store.updateBot({
    bot_id: 'bot-1',
    revision: 'r1',
    name: '新名A',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  assert.equal(first, null)
  assert.equal(store.getState().updateStateByBot['bot-1']?.uncertain, true)
  assert.equal(store.getState().updateStateByBot['bot-1']?.pendingCallRef, 'upd-ref-1')

  // resetUpdateError must not clear uncertain state.
  store.resetUpdateError('bot-1')
  assert.equal(store.getState().updateStateByBot['bot-1']?.pendingCallRef, 'upd-ref-1')

  // Blind resubmit before reconcile blocked.
  failUpdate = false
  assert.equal(
    await store.updateBot({
      bot_id: 'bot-1',
      revision: 'r1',
      name: '被改写的新名B',
      instructions: '',
      memory: '',
      project: 'proj',
      agent: 'codex',
      model: null,
      target_node: 'node-1',
      cwd: '/work',
    }),
    null,
  )
  assert.equal(fake.calls.filter((c) => c.method === 'bot_update').length, 1)

  // Reconcile confirms revision is still r1 -> resubmit replays exact original payload & revision & call_ref.
  assert.equal(await store.reconcileUpdate('bot-1'), 'not_found')
  const retried = await store.updateBot({
    bot_id: 'bot-1',
    revision: 'r999',
    name: '被改写的新名B',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  assert.ok(retried)
  const updateCalls = fake.calls.filter((c) => c.method === 'bot_update')
  assert.equal(updateCalls.length, 2)
  assert.equal(updateCalls[1].params.call_ref, 'upd-ref-1')
  assert.equal(updateCalls[1].params.revision, 'r1')
  assert.equal(updateCalls[1].params.name, '新名A')
  store.dispose()
})

test('uncertain bot_create and reconcileSend clear uncertain state without duplicate RPC when server already applied write', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `cr-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const createdBot = makeBot('bot-new', { call_ref: 'cr-ref-1', name: '新建测试助手', project: 'p1', cwd: '/repo', target_node: 'node-1' })
  let serverBots: BotProfile[] = []
  let serverMessages: BotThread['messages'] = []

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: serverBots }
    if (method === 'bot_get') {
      const bot = serverBots.find((b) => b.bot_id === params.bot_id) ?? createdBot
      return { bot, messages: serverMessages, next_before: null, pending: null } satisfies BotThread
    }
    if (method === 'bot_create') {
      // Simulate server actually created the bot, but response timed out before reaching client.
      serverBots = [createdBot]
      throw new Error('request timed out')
    }
    if (method === 'bot_send') {
      // Simulate server actually accepted the message, but response timed out.
      serverMessages = [
        { call_ref: String(params.call_ref), message_id: 'msg-applied', role: 'user', content: String(params.content), created_at_ms: 2000, proposals: [] },
      ]
      throw new Error('connection closed')
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  const createRes = await store.createBot({
    name: '新建测试助手',
    instructions: '',
    memory: '',
    project: 'p1',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/repo',
  })
  assert.equal(createRes, null)
  assert.equal(store.getState().createState.uncertain, true)
  // resetCreateError must not drop uncertain state; blind resubmit must be blocked.
  store.resetCreateError()
  assert.equal(store.getState().createState.uncertain, true)
  assert.equal(await store.createBot({ name: '别的名', agent: 'codex' }), null)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_create').length, 1)

  // Explicit reconcileCreate finds the already-created bot and clears uncertain state without resending.
  const recCreate = await store.reconcileCreate()
  assert.equal(recCreate.outcome, 'applied')
  assert.equal(store.getState().createState.uncertain, false)
  assert.equal(store.getState().selectedBotId, 'bot-new')
  assert.equal(fake.calls.filter((c) => c.method === 'bot_create').length, 1)

  // Uncertain send that already applied on server clears cleanly on reconcileSend without duplicate bot_send.
  store.setDraftText('bot-new', '确认已送达的消息')
  assert.equal(await store.sendMessage('bot-new'), null)
  assert.equal(store.getState().composers['bot-new']?.uncertain, true)
  assert.equal(await store.reconcileSend('bot-new'), 'applied')
  assert.equal(store.getState().composers['bot-new']?.uncertain, false)
  assert.equal(store.getState().composers['bot-new']?.text, '')
  assert.equal(fake.calls.filter((c) => c.method === 'bot_send').length, 1)
  store.dispose()
})

test('refresh failures surface errors even when history, bot list, or nodes already exist', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1')
  let failReads = false

  const fake = createFakeTransport('net-1', async (method) => {
    if (failReads) throw new Error('gateway timeout')
    if (method === 'nodes') {
      return {
        nodes: [{ device_id: 'node-1', name: 'Mac', local: true, online: true, revoked: false, max_seq: 1, head_hash: 'h1' }],
      }
    }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      return {
        bot,
        messages: [{ message_id: 'm1', role: 'user', content: '已有历史消息', created_at_ms: 1000, proposals: [] }],
        next_before: null,
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()
  assert.equal(store.getState().bots.length, 1)
  assert.equal(store.getState().nodes.length, 1)
  assert.equal(store.getState().threads['bot-1']?.thread?.messages.length, 1)

  // Now fail background and foreground refreshes: errors MUST appear while existing history stays intact.
  failReads = true
  await Promise.all([
    store.refreshBots({ background: true }),
    store.refreshThread('bot-1', { background: true }),
    store.refreshNodes(),
  ])

  assert.equal(store.getState().bots.length, 1)
  assert.ok(store.getState().listError)
  assert.equal(store.getState().threads['bot-1']?.thread?.messages.length, 1)
  assert.ok(store.getState().threads['bot-1']?.error)
  assert.equal(store.getState().nodes.length, 1)
  assert.ok(store.getState().nodesError)

  // Recovery clears the errors cleanly.
  failReads = false
  await store.refreshAll()
  assert.equal(store.getState().listError, null)
  assert.equal(store.getState().threads['bot-1']?.error, null)
  assert.equal(store.getState().nodesError, null)
  store.dispose()
})

test('stale bot_get and lagging replica cannot overwrite newer write-acknowledged messages or proposal state', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1', { revision: 'r1', updated_at_ms: 1000 })
  const initialThread: BotThread = {
    bot,
    messages: [
      {
        message_id: 'm1',
        role: 'assistant',
        content: '可以派发检查任务',
        created_at_ms: 1000,
        proposals: [
          {
            proposal_id: 'p1',
            draft: { title: '部署检查', prompt: 'check', cwd: '/work', target_node: 'node-1', agent: 'codex', model: null },
            state: 'pending',
            ticket_id: null,
            ticket: null,
          },
        ],
      },
    ],
    next_before: null,
    pending: null,
  }

  let slowGet: Deferred<BotThread> | null = null
  let replicaLagging = false

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      if (slowGet) {
        const d = slowGet
        slowGet = null
        return d.promise
      }
      if (replicaLagging) {
        // Lagging replica still shows p1 as pending!
        return initialThread
      }
      return initialThread
    }
    if (method === 'bot_decide') {
      return {
        bot: { ...bot, revision: 'r2', updated_at_ms: 2000 },
        messages: [
          {
            ...initialThread.messages[0],
            proposals: [
              {
                ...initialThread.messages[0].proposals[0],
                state: 'linked',
                ticket_id: makeTicket().ticket_id,
                ticket: makeTicket(),
              },
            ],
          },
        ],
        next_before: null,
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}: ${JSON.stringify(params)}`)
  })

  store.setTransport(fake.transport)
  await flush()

  // Start a slow read BEFORE deciding proposal p1.
  const pendingRead = deferred<BotThread>()
  slowGet = pendingRead
  const staleReadPromise = store.refreshThread('bot-1')

  // Decide p1 while slowGet is still in flight.
  const decided = await store.decideProposal('bot-1', 'p1', 'dispatch', {
    title: '部署检查',
    prompt: 'check',
    cwd: '/work',
    target_node: 'node-1',
    agent: 'codex',
    model: null,
  })
  assert.ok(decided)
  assert.equal(store.getState().threads['bot-1']?.thread?.messages[0].proposals[0].state, 'linked')

  // Resolve the earlier stale read: it MUST NOT overwrite p1 back to pending.
  pendingRead.resolve(initialThread)
  await staleReadPromise
  assert.equal(store.getState().threads['bot-1']?.thread?.messages[0].proposals[0].state, 'linked')

  // Now trigger a fresh read AFTER the write that hits a lagging replica returning p1 as pending.
  replicaLagging = true
  await store.refreshThread('bot-1')
  const stateAfterLag = store.getState().threads['bot-1']
  assert.equal(stateAfterLag?.thread?.messages[0].proposals[0].state, 'linked')
  assert.equal(stateAfterLag?.replicaLagging, true)

  // Attempting to decide an already-linked proposal must be rejected without calling bot_decide again.
  const decideCountBefore = fake.calls.filter((c) => c.method === 'bot_decide').length
  const doubleSubmit = await store.decideProposal('bot-1', 'p1', 'dismiss')
  assert.equal(doubleSubmit, null)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_decide').length, decideCountBefore)
  store.dispose()
})

test('pagination preserves older pages across background refresh and updates linked ticket on subscription', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1')
  let ticketState: 'open' | 'finished' = 'open'

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      if (params.before === 'cursor-1') {
        return {
          bot,
          messages: [
            { message_id: 'm1', role: 'user', content: '更早的消息', created_at_ms: 500, proposals: [] },
          ],
          next_before: null,
          pending: null,
        } satisfies BotThread
      }
      return {
        bot,
        messages: [
          {
            message_id: 'm2',
            role: 'assistant',
            content: '已派发',
            created_at_ms: 1000,
            proposals: [
              {
                proposal_id: 'p1',
                draft: { title: '部署检查', prompt: 'check', cwd: '/work', target_node: 'node-1', agent: 'codex', model: null },
                state: 'linked',
                ticket_id: makeTicket().ticket_id,
                ticket: makeTicket({
                  state: ticketState,
                  outcome: ticketState === 'finished' ? 'completed' : null,
                }),
              },
            ],
          },
        ],
        next_before: 'cursor-1',
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  // Load older page.
  await store.loadOlderMessages('bot-1')
  assert.deepEqual(
    store.getState().threads['bot-1']?.thread?.messages.map((m) => m.message_id),
    ['m1', 'm2'],
  )
  assert.equal(store.getState().threads['bot-1']?.thread?.next_before, null)

  // Linked ticket finishes and subscription pushes invalidate.
  ticketState = 'finished'
  fake.emit({ type: 'invalidate' })
  await new Promise((resolve) => setTimeout(resolve, 40))

  const updated = store.getState().threads['bot-1']?.thread
  assert.deepEqual(
    updated?.messages.map((m) => m.message_id),
    ['m1', 'm2'],
  )
  assert.equal(updated?.next_before, null)
  assert.equal(updated?.messages[1].proposals[0].ticket?.state, 'finished')
  assert.equal(updated?.messages[1].proposals[0].ticket?.outcome, 'completed')
  // Refresh must never trigger write RPCs.
  assert.equal(
    fake.calls.some((c) => ['bot_send', 'bot_decide', 'bot_create', 'bot_update'].includes(c.method)),
    false,
  )
  store.dispose()
})

test('bounded polling polls while pending and stops once assistant reply arrives', async () => {
  const store = createBotsStore({ pollIntervalMs: 20, maxPollTicks: 5, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1')
  let getCount = 0

  const fake = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      getCount += 1
      if (getCount < 3) {
        return {
          bot,
          messages: [{ message_id: 'u1', role: 'user', content: 'hi', created_at_ms: 1000, proposals: [] }],
          next_before: null,
          pending: 'u1',
        } satisfies BotThread
      }
      return {
        bot,
        messages: [
          { message_id: 'u1', role: 'user', content: 'hi', created_at_ms: 1000, proposals: [] },
          { message_id: 'a1', role: 'assistant', content: 'hello', created_at_ms: 1100, proposals: [] },
        ],
        next_before: null,
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await new Promise((resolve) => setTimeout(resolve, 120))

  assert.equal(store.getState().threads['bot-1']?.thread?.pending, null)
  assert.equal(store.getState().threads['bot-1']?.thread?.messages.length, 2)
  const countAtSettled = getCount
  await new Promise((resolve) => setTimeout(resolve, 80))
  // No more polling after settled.
  assert.equal(getCount, countAtSettled)
  store.dispose()
})

test('a new message with the same text on another Node cannot acknowledge or replay a lost send', async () => {
  const bot = makeBot('shared')
  const store = createBotsStore({ callRefFactory: () => 'original-ref' })
  const inFlight = deferred<BotThread>()
  const first = createFakeTransport('net', async (method) => {
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_get') return { bot, messages: [] }
    if (method === 'bot_send') return inFlight.promise
    throw new Error(method)
  })
  const second = createFakeTransport('net', async (method) => {
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_get') return {
      bot,
      pending: 'other-message',
      messages: [{ message_id: 'other-message', call_ref: 'other-ref', role: 'user', content: 'hello', created_at_ms: 2 }],
    }
    throw new Error(method)
  }, 2)
  store.setTransport(first.transport)
  await flush()
  store.setDraftText('shared', 'hello')
  const sending = store.sendMessage('shared')
  store.setTransport(null)
  store.setTransport({ ...second.transport, nodeId: 'node-2' })
  inFlight.reject(new Error('connection closed'))
  await sending
  await flush()
  await store.reconcileSend('shared')
  assert.equal(store.getState().composers.shared?.uncertain, true)
  assert.equal(store.getState().composers.shared?.pendingCallRef, 'original-ref')
  assert.equal(await store.sendMessage('shared'), null)
  assert.equal(second.calls.some((call) => call.method === 'bot_send'), false)
  store.dispose()
})

test('continuing an interrupted dispatch uses the recorded decision and frozen draft', async () => {
  const bot = makeBot('shared')
  const draft = { title: 'Release', prompt: 'Run tests', target_node: 'node-1', cwd: '/project', agent: 'codex' }
  const proposal = { proposal_id: 'p1', decision_ref: 'approved', state: 'dispatching', ticket_id: 'expected', draft }
  const thread = { bot, messages: [{ message_id: 'm1', role: 'assistant', content: 'Review', created_at_ms: 2, proposals: [proposal] }] }
  const target = createFakeTransport('net', async (method) => {
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_get' || method === 'bot_decide') return thread
    throw new Error(method)
  })
  const store = createBotsStore()
  store.setTransport(target.transport)
  await flush()
  await store.refreshThread('shared')
  await store.decideProposal('shared', 'p1', 'dismiss')
  await store.decideProposal('shared', 'p1', 'dispatch', { ...draft, cwd: '/other' })
  const decisions = target.calls.filter((call) => call.method === 'bot_decide')
  assert.equal(decisions.length, 1)
  assert.equal(decisions[0].params.call_ref, 'approved')
  assert.deepEqual(decisions[0].params.draft, draft)
  store.dispose()
})

test('same-network transport switch mid-write downgrades all 4 operations from busy to uncertain without losing call_ref or request', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `sw-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const bot = makeBot('bot-1', { revision: 'r1', name: '原名' })
  const originalDraft = {
    title: '发版检查',
    prompt: 'pnpm test',
    cwd: '/work',
    target_node: 'node-1',
    agent: 'codex',
    model: null,
  }
  const baseThread: BotThread = {
    bot,
    messages: [
      {
        message_id: 'm1',
        role: 'assistant',
        content: '可以派发',
        created_at_ms: 1000,
        proposals: [
          {
            proposal_id: 'p1',
            draft: originalDraft,
            state: 'pending',
            ticket_id: null,
            ticket: null,
          },
        ],
      },
    ],
    next_before: null,
    pending: null,
  }

  const createDef = deferred<BotProfile>()
  const updateDef = deferred<BotProfile>()
  const decideDef = deferred<BotThread>()
  const sendDef = deferred<BotThread>()

  const gen1 = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') return baseThread
    if (method === 'bot_create') return createDef.promise
    if (method === 'bot_update') return updateDef.promise
    if (method === 'bot_decide') return decideDef.promise
    if (method === 'bot_send') return sendDef.promise
    throw new Error(`unexpected ${method}`)
  }, 1)

  const createdBot = makeBot('bot-created', { call_ref: 'sw-ref-1', name: '新助手' })
  let serverBots = [bot]
  let serverThread = baseThread

  const gen2 = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: serverBots }
    if (method === 'bot_get') return serverThread
    if (method === 'bot_create') {
      serverBots = [createdBot, ...serverBots]
      return createdBot
    }
    if (method === 'bot_update') {
      const updated = { ...bot, revision: 'r2', name: String(params.name), call_ref: String(params.call_ref), updated_at_ms: 2000 }
      serverThread = { ...serverThread, bot: updated }
      return updated
    }
    if (method === 'bot_decide') {
      serverThread = {
        ...serverThread,
        messages: [
          {
            ...serverThread.messages[0],
            proposals: [
              {
                ...serverThread.messages[0].proposals[0],
                state: 'linked',
                decision_ref: String(params.call_ref),
                ticket_id: makeTicket().ticket_id,
                ticket: makeTicket(),
              },
            ],
          },
        ],
      }
      return serverThread
    }
    if (method === 'bot_send') {
      serverThread = {
        ...serverThread,
        messages: [
          ...serverThread.messages,
          {
            message_id: 'msg-u2',
            call_ref: String(params.call_ref),
            role: 'user',
            content: String(params.content),
            created_at_ms: 2500,
            proposals: [],
          },
        ],
      }
      return serverThread
    }
    throw new Error(`unexpected ${method}`)
  }, 2)

  store.setTransport(gen1.transport)
  await flush()

  store.setDraftText('bot-1', '继续检查')
  store.setDraftIntent('bot-1', 'ticket')

  const pCreate = store.createBot({ name: '新助手', agent: 'codex', cwd: '/work' })
  const pUpdate = store.updateBot({
    bot_id: 'bot-1',
    revision: 'r1',
    name: '更新名',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  const pDecide = store.decideProposal('bot-1', 'p1', 'dispatch', originalDraft)
  const pSend = store.sendMessage('bot-1')

  // All 4 are busy/sending mid-flight on gen1.
  assert.equal(store.getState().createState.busy, true)
  assert.equal(store.getState().updateStateByBot['bot-1']?.busy, true)
  assert.equal(store.getState().proposalDecisions['bot-1:p1']?.busy, true)
  assert.equal(store.getState().composers['bot-1']?.sending, true)

  // Switch transport within the same personal network (gen1 -> gen2) mid-write.
  gen1.invalidate()
  store.setTransport(gen2.transport)

  // Immediately cleared busy/sending/reconciling and downgraded to uncertain with exact call_refs.
  const afterSwitch = store.getState()
  assert.equal(afterSwitch.createState.busy, false)
  assert.equal(afterSwitch.createState.reconciling, false)
  assert.equal(afterSwitch.createState.uncertain, true)
  assert.equal(afterSwitch.createState.reconciled, false)
  assert.equal(afterSwitch.createState.pendingCallRef, 'sw-ref-1')

  assert.equal(afterSwitch.updateStateByBot['bot-1']?.busy, false)
  assert.equal(afterSwitch.updateStateByBot['bot-1']?.reconciling, false)
  assert.equal(afterSwitch.updateStateByBot['bot-1']?.uncertain, true)
  assert.equal(afterSwitch.updateStateByBot['bot-1']?.reconciled, false)
  assert.equal(afterSwitch.updateStateByBot['bot-1']?.pendingCallRef, 'sw-ref-2')

  assert.equal(afterSwitch.proposalDecisions['bot-1:p1']?.busy, false)
  assert.equal(afterSwitch.proposalDecisions['bot-1:p1']?.reconciling, false)
  assert.equal(afterSwitch.proposalDecisions['bot-1:p1']?.uncertain, true)
  assert.equal(afterSwitch.proposalDecisions['bot-1:p1']?.reconciled, false)
  assert.equal(afterSwitch.proposalDecisions['bot-1:p1']?.callRef, 'sw-ref-3')

  assert.equal(afterSwitch.composers['bot-1']?.sending, false)
  assert.equal(afterSwitch.composers['bot-1']?.reconciling, false)
  assert.equal(afterSwitch.composers['bot-1']?.uncertain, true)
  assert.equal(afterSwitch.composers['bot-1']?.reconciled, false)
  assert.equal(afterSwitch.composers['bot-1']?.pendingCallRef, 'sw-ref-4')
  assert.equal(afterSwitch.composers['bot-1']?.acceptingNode, 'node-1')

  // Late gen1 errors/resolutions must not clear uncertain state or touch gen2.
  createDef.reject(new Error('invalid'))
  updateDef.reject(new Error('conflict'))
  decideDef.reject(new Error('not pending'))
  sendDef.reject(new Error('rejected'))
  await Promise.all([pCreate, pUpdate, pDecide, pSend])
  await flush()

  assert.equal(store.getState().createState.uncertain, true)
  assert.equal(store.getState().updateStateByBot['bot-1']?.uncertain, true)
  assert.equal(store.getState().proposalDecisions['bot-1:p1']?.uncertain, true)
  assert.equal(store.getState().composers['bot-1']?.uncertain, true)

  // Blind resubmits before explicit reconciliation must all be blocked.
  assert.equal(await store.createBot({ name: '改名', agent: 'codex' }), null)
  assert.equal(
    await store.updateBot({
      bot_id: 'bot-1',
      revision: 'r1',
      name: '改名',
      instructions: '',
      memory: '',
      project: 'proj',
      agent: 'codex',
      model: null,
      target_node: 'node-1',
      cwd: '/work',
    }),
    null,
  )
  assert.equal(await store.decideProposal('bot-1', 'p1', 'dispatch', originalDraft), null)
  assert.equal(await store.sendMessage('bot-1'), null)
  assert.equal(
    gen2.calls.some((c) => ['bot_create', 'bot_update', 'bot_decide', 'bot_send'].includes(c.method)),
    false,
  )

  // Explicit reconciliation unlocks exact replay with original call_refs and payloads.
  assert.equal((await store.reconcileCreate()).outcome, 'not_found')
  assert.equal(await store.reconcileUpdate('bot-1'), 'not_found')
  assert.equal(await store.reconcileProposal('bot-1', 'p1'), 'not_found')
  assert.equal(await store.reconcileSend('bot-1'), 'not_found')

  assert.ok(await store.createBot({ name: '篡改名', agent: 'claude' }))
  assert.ok(
    await store.updateBot({
      bot_id: 'bot-1',
      revision: 'r999',
      name: '篡改名',
      instructions: '',
      memory: '',
      project: 'proj',
      agent: 'codex',
      model: null,
      target_node: 'node-1',
      cwd: '/work',
    }),
  )
  assert.ok(await store.decideProposal('bot-1', 'p1', 'dispatch', { ...originalDraft, title: '篡改标题' }))
  assert.ok(await store.sendMessage('bot-1'))

  assert.equal(gen2.calls.find((c) => c.method === 'bot_create')?.params.call_ref, 'sw-ref-1')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_create')?.params.name, '新助手')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_update')?.params.call_ref, 'sw-ref-2')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_update')?.params.revision, 'r1')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_update')?.params.name, '更新名')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_decide')?.params.call_ref, 'sw-ref-3')
  assert.equal(
    (gen2.calls.find((c) => c.method === 'bot_decide')?.params.draft as Record<string, unknown>).title,
    '发版检查',
  )
  assert.equal(gen2.calls.find((c) => c.method === 'bot_send')?.params.call_ref, 'sw-ref-4')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_send')?.params.content, '继续检查')
  assert.equal(gen2.calls.find((c) => c.method === 'bot_send')?.params.intent, 'ticket')
  store.dispose()
})

test('disconnect -> null -> new generation preserves all pending writes, reconciles by call_ref, and enforces acceptingNode for send retry', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `dn-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const bot = makeBot('bot-1', { revision: 'r1', name: '原名' })
  const draft = {
    title: '回归测试',
    prompt: 'pnpm test',
    cwd: '/work',
    target_node: 'node-1',
    agent: 'codex',
    model: null,
  }
  const initialThread: BotThread = {
    bot,
    messages: [
      {
        message_id: 'm1',
        role: 'assistant',
        content: '建议执行',
        created_at_ms: 1000,
        proposals: [{ proposal_id: 'p1', draft, state: 'pending', ticket_id: null, ticket: null }],
      },
    ],
    next_before: null,
    pending: null,
  }

  const createDef = deferred<BotProfile>()
  const updateDef = deferred<BotProfile>()
  const decideDef = deferred<BotThread>()
  const sendDef = deferred<BotThread>()

  const gen1 = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') return initialThread
    if (method === 'bot_create') return createDef.promise
    if (method === 'bot_update') return updateDef.promise
    if (method === 'bot_decide') return decideDef.promise
    if (method === 'bot_send') return sendDef.promise
    throw new Error(`unexpected ${method}`)
  }, 1)

  store.setTransport(gen1.transport)
  await flush()
  store.setDraftText('bot-1', '发给原节点')

  const pCreate = store.createBot({ name: '已落地助手', agent: 'codex' })
  const pUpdate = store.updateBot({
    bot_id: 'bot-1',
    revision: 'r1',
    name: '本地修改',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  const pDecide = store.decideProposal('bot-1', 'p1', 'dispatch', draft)
  const pSend = store.sendMessage('bot-1')

  // Closing/reopening a form while the server is still processing must preserve its owner.
  store.resetCreateError()
  store.resetUpdateError('bot-1')
  store.clearProposalError('bot-1', 'p1')
  assert.equal(store.getState().createState.pendingRequest?.name, '已落地助手')
  assert.equal(store.getState().updateStateByBot['bot-1'].pendingRequest?.name, '本地修改')
  assert.equal(store.getState().proposalDecisions['bot-1:p1'].busy, true)

  // Disconnect to null (twice) while all 4 writes are in-flight.
  gen1.invalidate()
  store.setTransport(null)
  store.setTransport(null)
  assert.equal(store.getState().connected, false)
  assert.equal(store.getState().createState.uncertain, false)

  createDef.reject(new Error('disconnected'))
  updateDef.reject(new Error('disconnected'))
  decideDef.reject(new Error('disconnected'))
  sendDef.reject(new Error('disconnected'))
  await Promise.all([pCreate, pUpdate, pDecide, pSend])

  // Reconnect on node-2 (different acceptingNode) where:
  // - create was NOT yet applied (stays uncertain until explicit reconcile)
  // - update was conflicted by another device (different call_ref, rev r2)
  // - proposal was dismissed by another device (different decision_ref)
  // - send is not present
  const remoteBot = makeBot('bot-1', { revision: 'r2', name: '他端修改', call_ref: 'other-upd', updated_at_ms: 2000 })
  const createdBot = makeBot('bot-new', { call_ref: 'dn-ref-1', name: '已落地助手' })
  let includeCreatedOnList = false

  const gen2OtherNode = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: includeCreatedOnList ? [createdBot, remoteBot] : [remoteBot] }
    if (method === 'bot_get') {
      return {
        bot: remoteBot,
        messages: [
          {
            message_id: 'm1',
            role: 'assistant',
            content: '建议执行',
            created_at_ms: 1000,
            proposals: [
              { proposal_id: 'p1', decision_ref: 'other-dec', draft, state: 'dismissed', ticket_id: null, ticket: null },
            ],
          },
        ],
        next_before: null,
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  }, 2)

  store.setTransport({ ...gen2OtherNode.transport, nodeId: 'node-2' })

  // Synchronously restored all 4 pending writes for net-1 before async reads finish.
  assert.equal(store.getState().createState.uncertain, true)
  assert.equal(store.getState().createState.pendingCallRef, 'dn-ref-1')
  assert.equal(store.getState().updateStateByBot['bot-1']?.uncertain, true)
  assert.equal(store.getState().updateStateByBot['bot-1']?.pendingCallRef, 'dn-ref-2')
  assert.equal(store.getState().proposalDecisions['bot-1:p1']?.uncertain, true)
  assert.equal(store.getState().proposalDecisions['bot-1:p1']?.callRef, 'dn-ref-3')
  assert.equal(store.getState().composers['bot-1']?.uncertain, true)
  assert.equal(store.getState().composers['bot-1']?.pendingCallRef, 'dn-ref-4')
  assert.equal(store.getState().composers['bot-1']?.acceptingNode, 'node-1')

  await flush()

  // Update & proposal reconciled against server state (conflict / other-device decision cleared uncertain).
  assert.equal(store.getState().updateStateByBot['bot-1']?.uncertain, false)
  assert.match(store.getState().updateStateByBot['bot-1']?.error ?? '', /其他设备已更新/)
  assert.equal(store.getState().proposalDecisions['bot-1:p1']?.uncertain, false)
  assert.match(store.getState().proposalDecisions['bot-1:p1']?.error ?? '', /其他设备处理/)

  // Create was not found on auto-refresh, so it must NOT unlock blind retry until explicit reconcileCreate.
  assert.equal(store.getState().createState.uncertain, true)
  assert.equal(store.getState().createState.reconciled, false)
  assert.equal(await store.createBot({ name: '重复', agent: 'codex' }), null)

  // Now server shows createdBot with matching call_ref -> explicit reconcileCreate returns applied without duplicate RPC.
  includeCreatedOnList = true
  const recCreate = await store.reconcileCreate()
  assert.equal(recCreate.outcome, 'applied')
  assert.equal(gen2OtherNode.calls.some((c) => c.method === 'bot_create'), false)

  // On node-2, send must stay blocked because acceptingNode is node-1.
  assert.equal(await store.reconcileSend('bot-1'), 'failed')
  assert.equal(store.getState().composers['bot-1']?.reconciled, false)
  assert.equal(store.getState().composers['bot-1']?.acceptingNode, 'node-1')
  assert.equal(await store.sendMessage('bot-1'), null)
  assert.equal(gen2OtherNode.calls.some((c) => c.method === 'bot_send'), false)

  // Reconnect back to original acceptingNode (node-1) -> reconcileSend confirms not_found and same-target retry succeeds!
  const gen3SameNode = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [createdBot, remoteBot] }
    if (method === 'bot_get') return { bot: remoteBot, messages: [], next_before: null, pending: null }
    if (method === 'bot_send') {
      return {
        bot: remoteBot,
        messages: [
          {
            message_id: 'u-retry',
            call_ref: String(params.call_ref),
            role: 'user',
            content: String(params.content),
            created_at_ms: 3000,
            proposals: [],
          },
        ],
        next_before: null,
        pending: 'u-retry',
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  }, 3)

  store.setTransport({ ...gen3SameNode.transport, nodeId: 'node-1' })
  await flush()
  assert.equal(store.getState().composers['bot-1']?.acceptingNode, 'node-1')
  assert.equal(await store.reconcileSend('bot-1'), 'not_found')
  assert.ok(await store.sendMessage('bot-1'))
  const sends = gen3SameNode.calls.filter((c) => c.method === 'bot_send')
  assert.equal(sends.length, 1)
  assert.equal(sends[0].params.call_ref, 'dn-ref-4')
  assert.equal(sends[0].params.content, '发给原节点')
  store.dispose()
})

test('network switch isolates pending writes per network and late stale errors never clear active guards or rebind', async () => {
  let refIndex = 0
  const store = createBotsStore({
    callRefFactory: () => `iso-ref-${++refIndex}`,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
  })
  const botA = makeBot('shared-bot', { revision: 'r1', name: 'NetA Bot' })
  const botB = makeBot('shared-bot', { revision: 'r1', name: 'NetB Bot' })
  const draft = { title: '任务', prompt: 'run', cwd: '/work', target_node: 'node-1', agent: 'codex', model: null }
  const makeInitialThread = (bot: BotProfile): BotThread => ({
    bot,
    messages: [
      {
        message_id: 'm1',
        role: 'assistant',
        content: '提议',
        created_at_ms: 1000,
        proposals: [{ proposal_id: 'p1', draft, state: 'pending', ticket_id: null, ticket: null }],
      },
    ],
    next_before: null,
    pending: null,
  })

  const aCreate = deferred<BotProfile>()
  const aUpdate = deferred<BotProfile>()
  const aDecide = deferred<BotThread>()
  const aSend = deferred<BotThread>()

  const bCreate = deferred<BotProfile>()
  const bUpdate = deferred<BotProfile>()
  const bDecide = deferred<BotThread>()
  const bSend = deferred<BotThread>()

  const netA = createFakeTransport('net-a', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [botA] }
    if (method === 'bot_get') return makeInitialThread(botA)
    if (method === 'bot_create') return aCreate.promise
    if (method === 'bot_update') return aUpdate.promise
    if (method === 'bot_decide') return aDecide.promise
    if (method === 'bot_send') return aSend.promise
    throw new Error(`unexpected ${method}`)
  }, 1)

  const netB = createFakeTransport('net-b', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [botB] }
    if (method === 'bot_get') return makeInitialThread(botB)
    if (method === 'bot_create') return bCreate.promise
    if (method === 'bot_update') return bUpdate.promise
    if (method === 'bot_decide') return bDecide.promise
    if (method === 'bot_send') return bSend.promise
    throw new Error(`unexpected ${method}`)
  }, 1)

  store.setTransport(netA.transport)
  await flush()
  store.setDraftText('shared-bot', 'A消息')
  const pACreate = store.createBot({ name: 'A新', agent: 'codex' })
  const pAUpdate = store.updateBot({
    bot_id: 'shared-bot',
    revision: 'r1',
    name: 'A改',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  const pADecide = store.decideProposal('shared-bot', 'p1', 'dispatch', draft)
  const pASend = store.sendMessage('shared-bot')

  // Switch to net-b: net-a pending writes must not leak into net-b.
  netA.invalidate()
  store.setTransport(netB.transport)
  assert.equal(store.getState().createState.uncertain, false)
  assert.equal(store.getState().updateStateByBot['shared-bot'], undefined)
  assert.equal(store.getState().proposalDecisions['shared-bot:p1'], undefined)
  assert.equal(store.getState().composers['shared-bot'], undefined)
  await flush()

  // Start concurrent writes on net-b using the same bot_id and proposal_id.
  store.setDraftText('shared-bot', 'B消息')
  const pBCreate = store.createBot({ name: 'B新', agent: 'codex' })
  const pBUpdate = store.updateBot({
    bot_id: 'shared-bot',
    revision: 'r1',
    name: 'B改',
    instructions: '',
    memory: '',
    project: 'proj',
    agent: 'codex',
    model: null,
    target_node: 'node-1',
    cwd: '/work',
  })
  const pBDecide = store.decideProposal('shared-bot', 'p1', 'dispatch', draft)
  const pBSend = store.sendMessage('shared-bot')

  // Settle all stale net-a callbacks with errors while net-b writes are still in flight.
  aCreate.reject(new Error('network closed'))
  aUpdate.reject(new Error('network closed'))
  aDecide.reject(new Error('network closed'))
  aSend.reject(new Error('network closed'))
  await Promise.all([pACreate, pAUpdate, pADecide, pASend])

  // Stale net-a finally blocks MUST NOT have cleared net-b's active single-flight guards!
  assert.equal(await store.createBot({ name: 'B重复', agent: 'codex' }), null)
  assert.equal(
    await store.updateBot({
      bot_id: 'shared-bot',
      revision: 'r1',
      name: 'B重复',
      instructions: '',
      memory: '',
      project: 'proj',
      agent: 'codex',
      model: null,
      target_node: 'node-1',
      cwd: '/work',
    }),
    null,
  )
  assert.equal(await store.decideProposal('shared-bot', 'p1', 'dispatch', draft), null)
  assert.equal(await store.sendMessage('shared-bot'), null)
  assert.equal(netB.calls.filter((c) => c.method === 'bot_create').length, 1)
  assert.equal(netB.calls.filter((c) => c.method === 'bot_update').length, 1)
  assert.equal(netB.calls.filter((c) => c.method === 'bot_decide').length, 1)
  assert.equal(netB.calls.filter((c) => c.method === 'bot_send').length, 1)

  // Complete net-b writes cleanly.
  bCreate.resolve(makeBot('bot-b-new', { call_ref: 'iso-ref-5', name: 'B新' }))
  bUpdate.resolve({ ...botB, revision: 'r2', name: 'B改', call_ref: 'iso-ref-6', updated_at_ms: 2000 })
  bDecide.resolve({ ...makeInitialThread(botB), messages: [] })
  bSend.resolve({ ...makeInitialThread(botB), messages: [] })
  await Promise.all([pBCreate, pBUpdate, pBDecide, pBSend])

  // Switch back to net-a: only net-a's original pending writes are restored with exact call_refs.
  const netA2 = createFakeTransport('net-a', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [botA] }
    if (method === 'bot_get') return makeInitialThread(botA)
    throw new Error(`unexpected ${method}`)
  }, 2)
  store.setTransport(netA2.transport)
  assert.equal(store.getState().createState.uncertain, true)
  assert.equal(store.getState().createState.pendingCallRef, 'iso-ref-1')
  assert.equal(store.getState().updateStateByBot['shared-bot']?.pendingCallRef, 'iso-ref-2')
  assert.equal(store.getState().proposalDecisions['shared-bot:p1']?.callRef, 'iso-ref-3')
  assert.equal(store.getState().composers['shared-bot']?.pendingCallRef, 'iso-ref-4')
  assert.equal(store.getState().composers['shared-bot']?.text, 'A消息')
  store.dispose()
})

test('older paginated proposal beyond 30 turns updates through pending -> dispatching -> linked -> terminal report boundedly', async () => {
  const store = createBotsStore({
    pageSize: 30,
    pollIntervalMs: 25,
    maxPollTicks: 10,
    subscribeDebounceMs: 10,
    callRefFactory: () => 'old-card-ref-1',
  })
  const bot = makeBot('bot-1')
  const ticketId = `tkt-${'c'.repeat(64)}`
  const oldDraft = {
    title: '旧回合工单',
    prompt: 'cargo test',
    cwd: '/work',
    target_node: 'node-1',
    agent: 'codex',
    model: null,
  }

  let proposalState: 'pending' | 'dispatching' | 'linked' = 'pending'
  let proposalDecisionRef: string | null = null
  let ticketPhase: 'none' | 'open' | 'finished' = 'none'
  let totalTurns = 35 // turns 6..35 are tail (30 turns), turns 1..5 are older page 1, turns -4..0 are older page 2.

  function buildTurnMessages(turnNum: number): BotThread['messages'] {
    const id = `u-${turnNum}`
    const msgs: BotThread['messages'] = [
      { message_id: id, role: 'user', content: `问题 ${turnNum}`, created_at_ms: turnNum * 100, proposals: [] },
    ]
    if (turnNum === 2) {
      const ticket =
        ticketPhase === 'none'
          ? null
          : makeTicket({
              ticket_id: ticketId,
              title: oldDraft.title,
              state: ticketPhase === 'open' ? 'open' : 'finished',
              outcome: ticketPhase === 'finished' ? 'completed' : null,
              finished_at_ms: ticketPhase === 'finished' ? 999999 : null,
            })
      msgs.push({
        message_id: `reply-${id}`,
        role: 'assistant',
        content: '可以派发旧回合工单',
        created_at_ms: turnNum * 100 + 10,
        proposals: [
          {
            proposal_id: 'p-old',
            decision_ref: proposalDecisionRef,
            draft: oldDraft,
            state: proposalState,
            ticket_id: ticket ? ticketId : null,
            ticket,
          },
        ],
      })
      if (ticketPhase === 'finished') {
        msgs.push({
          message_id: `report-${ticketId}`,
          role: 'assistant',
          content: `工单「${oldDraft.title}」已完成\nall checks passed`,
          created_at_ms: 999999,
          proposals: [],
        })
      }
    } else {
      msgs.push({
        message_id: `reply-${id}`,
        role: 'assistant',
        content: `回复 ${turnNum}`,
        created_at_ms: turnNum * 100 + 10,
        proposals: [],
      })
    }
    return msgs
  }

  function buildRange(fromTurn: number, toTurn: number): BotThread['messages'] {
    const out: BotThread['messages'] = []
    for (let t = fromTurn; t <= toTurn; t += 1) {
      out.push(...buildTurnMessages(t))
    }
    return out
  }

  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      const before = typeof params.before === 'string' ? params.before : null
      if (!before) {
        const start = totalTurns - 29
        return {
          bot,
          messages: buildRange(start, totalTurns),
          next_before: `u-${start}`,
          pending: null,
        } satisfies BotThread
      }
      if (before === 'u-6') {
        return {
          bot,
          messages: buildRange(1, 5),
          next_before: 'u-1',
          pending: null,
        } satisfies BotThread
      }
      if (before === 'u-1') {
        return {
          bot,
          messages: buildRange(-4, 0),
          next_before: null,
          pending: null,
        } satisfies BotThread
      }
      throw new Error(`unexpected cursor ${before}`)
    }
    if (method === 'bot_decide') {
      assert.equal(params.proposal_id, 'p-old')
      proposalState = 'dispatching'
      proposalDecisionRef = String(params.call_ref)
      // Simulate a reply page that does not contain the older proposal.
      const start = totalTurns - 29
      return {
        bot: { ...bot, updated_at_ms: 5000 },
        messages: buildRange(start, totalTurns),
        next_before: `u-${start}`,
        pending: null,
      } satisfies BotThread
    }
    throw new Error(`unexpected ${method}`)
  })

  store.setTransport(fake.transport)
  await flush()

  // Load older page 1 (contains p-old on turn 2) and older page 2 (no proposals).
  await store.loadOlderMessages('bot-1')
  await store.loadOlderMessages('bot-1')
  assert.equal(store.getState().threads['bot-1']?.thread?.next_before, null)
  const beforeCallsToPage2 = fake.calls.filter((c) => c.method === 'bot_get' && c.params.before === 'u-1').length
  assert.equal(beforeCallsToPage2, 1)

  const getOldProposal = () =>
    store
      .getState()
      .threads['bot-1']?.thread?.messages.flatMap((m) => m.proposals)
      .find((p) => p.proposal_id === 'p-old')

  assert.equal(getOldProposal()?.state, 'pending')

  // 1. pending -> dispatching immediately upon decideProposal (even though bot_decide returns only tail!).
  const decided = await store.decideProposal('bot-1', 'p-old', 'dispatch', oldDraft)
  assert.ok(decided)
  assert.equal(getOldProposal()?.state, 'dispatching')
  assert.equal(getOldProposal()?.decision_ref, 'old-card-ref-1')
  // Page 2 (no proposals) must NOT have been re-fetched.
  assert.equal(fake.calls.filter((c) => c.method === 'bot_get' && c.params.before === 'u-1').length, 1)

  // 2. dispatching -> linked (open) via polling/refresh.
  proposalState = 'linked'
  ticketPhase = 'open'
  await store.refreshThread('bot-1', { background: true })
  assert.equal(getOldProposal()?.state, 'linked')
  assert.equal(getOldProposal()?.ticket?.state, 'open')

  // 3. linked (open) -> linked (finished) + appended report-tkt-old while tail also gains newer turn 36.
  ticketPhase = 'finished'
  totalTurns = 36
  await store.refreshThread('bot-1', { background: true })

  const finalThread = store.getState().threads['bot-1']?.thread
  assert.ok(finalThread)
  assert.equal(getOldProposal()?.state, 'linked')
  assert.equal(getOldProposal()?.ticket?.state, 'finished')
  assert.equal(getOldProposal()?.ticket?.outcome, 'completed')

  // The ticket ended after every loaded turn, so its report closes the thread across pages.
  assert.equal(finalThread.messages.at(-1)?.message_id, `report-${ticketId}`)
  assert.ok(finalThread.messages.some((m) => m.message_id === 'u-36'))

  // 4. Once settled (terminal + report), further refreshes do ZERO older-page fetches and zero duplicate decides.
  const olderGetsAtSettled = fake.calls.filter((c) => c.method === 'bot_get' && c.params.before !== undefined).length
  await store.refreshThread('bot-1', { background: true })
  assert.equal(
    fake.calls.filter((c) => c.method === 'bot_get' && c.params.before !== undefined).length,
    olderGetsAtSettled,
  )
  assert.equal(fake.calls.filter((c) => c.method === 'bot_get' && c.params.before === 'u-1').length, 1)
  assert.equal(fake.calls.filter((c) => c.method === 'bot_decide').length, 1)
  store.dispose()
})

test('interrupted decideProposal on an older paginated card survives disconnect -> null -> reconnect and reconciles via cursor', async () => {
  const store = createBotsStore({
    pageSize: 30,
    pollIntervalMs: 5000,
    subscribeDebounceMs: 10,
    callRefFactory: () => 'old-interrupted-ref',
  })
  const bot = makeBot('bot-1')
  const draft = { title: '旧卡片', prompt: 'run', cwd: '/work', target_node: 'node-1', agent: 'codex', model: null }
  const tailMessages: BotThread['messages'] = [
    { message_id: 'u-31', role: 'user', content: '最新', created_at_ms: 3100, proposals: [] },
  ]
  let oldState: 'pending' | 'linked' = 'pending'
  const buildOlderPage = (): BotThread => ({
    bot,
    messages: [
      {
        message_id: 'reply-u-1',
        role: 'assistant',
        content: '旧提议',
        created_at_ms: 100,
        proposals: [
          {
            proposal_id: 'p-old',
            decision_ref: oldState === 'linked' ? 'old-interrupted-ref' : null,
            draft,
            state: oldState,
            ticket_id: oldState === 'linked' ? makeTicket().ticket_id : null,
            ticket: oldState === 'linked' ? makeTicket() : null,
          },
        ],
      },
    ],
    next_before: null,
    pending: null,
  })

  const decideDef = deferred<BotThread>()
  const gen1 = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      if (params.before === 'u-31') return buildOlderPage()
      return { bot, messages: tailMessages, next_before: 'u-31', pending: null }
    }
    if (method === 'bot_decide') return decideDef.promise
    throw new Error(`unexpected ${method}`)
  }, 1)

  store.setTransport(gen1.transport)
  await flush()
  await store.loadOlderMessages('bot-1')

  const deciding = store.decideProposal('bot-1', 'p-old', 'dispatch', draft)
  gen1.invalidate()
  store.setTransport(null)
  decideDef.reject(new Error('connection closed'))
  await deciding

  const gen2 = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      if (params.before === 'u-31') return buildOlderPage()
      return { bot, messages: tailMessages, next_before: 'u-31', pending: null }
    }
    if (method === 'bot_decide') {
      oldState = 'linked'
      return { bot, messages: tailMessages, next_before: 'u-31', pending: null }
    }
    throw new Error(`unexpected ${method}`)
  }, 2)

  store.setTransport(gen2.transport)
  await flush()

  // Even though threads only loaded tail after disconnect->null->reconnect, proposalDecisions is preserved.
  assert.equal(store.getState().proposalDecisions['bot-1:p-old']?.uncertain, true)
  assert.equal(store.getState().proposalDecisions['bot-1:p-old']?.callRef, 'old-interrupted-ref')
  assert.equal(await store.decideProposal('bot-1', 'p-old', 'dispatch', draft), null)

  // Explicit reconcileProposal probes older page via saved cursor, confirms still pending, and unlocks exact retry.
  assert.equal(await store.reconcileProposal('bot-1', 'p-old'), 'not_found')
  assert.equal(gen2.calls.some((c) => c.method === 'bot_get' && c.params.before === 'u-31'), true)

  const retried = await store.decideProposal('bot-1', 'p-old', 'dispatch', { ...draft, title: '改写' })
  assert.ok(retried)
  const decideCalls = gen2.calls.filter((c) => c.method === 'bot_decide')
  assert.equal(decideCalls.length, 1)
  assert.equal(decideCalls[0].params.call_ref, 'old-interrupted-ref')
  assert.equal((decideCalls[0].params.draft as Record<string, unknown>).title, '旧卡片')
  store.dispose()
})

test('one refresh reaches a remotely resolved proposal on the seventh loaded page with bounded parallel reads', async () => {
  const store = createBotsStore({ pageSize: 1, pollIntervalMs: 5000 })
  const bot = makeBot('bot-history')
  let remoteDismissed = false
  let active = 0
  let peak = 0
  const fake = createFakeTransport('net-history', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    assert.equal(method, 'bot_get')
    const n = params.before ? Number(String(params.before).slice(2)) - 1 : 8
    active += 1
    peak = Math.max(peak, active)
    await Promise.resolve()
    active -= 1
    const dismissed = n === 1 && remoteDismissed
    return {
      bot, next_before: n === 1 ? null : 'u-' + n, pending: null,
      messages: [
        { message_id: 'u-' + n, role: 'user', content: 'draft', created_at_ms: n * 2, proposals: [] },
        {
          message_id: 'reply-u-' + n, role: 'assistant', content: 'review', created_at_ms: n * 2 + 1,
          proposals: [{
            proposal_id: 'proposal-' + n, state: dismissed ? 'dismissed' : 'pending',
            decision_ref: dismissed ? 'other-device' : null, ticket_id: null, ticket: null,
            draft: { title: 'check', prompt: 'compile', agent: 'codex', target_node: 'node-1', cwd: '/work' },
          }],
        },
      ],
    } satisfies BotThread
  })
  store.setTransport(fake.transport)
  try {
    await flush()
    for (let i = 0; i < 7; i += 1) await store.loadOlderMessages(bot.bot_id)
    const first = () => store.getState().threads[bot.bot_id].thread?.messages[1].proposals[0]
    assert.equal(first()?.proposal_id, 'proposal-1')
    assert.equal(first()?.state, 'pending')
    remoteDismissed = true
    await store.refreshThread(bot.bot_id)
    assert.equal(first()?.state, 'dismissed')
    assert.equal(store.getState().threads[bot.bot_id].thread?.next_before, null)
    assert.ok(peak <= 6)
  } finally {
    store.dispose()
  }
})

test('a 32-turn write receipt cannot append old turns behind a smaller 30-turn read', async () => {
  const store = createBotsStore({ pageSize: 30, callRefFactory: () => 'newest-turn' })
  const bot = makeBot('bot-page-boundary')
  const messages: BotThread['messages'] = Array.from({ length: 32 }, (_, i) => ({
    message_id: 'q-' + i, role: 'user', content: 'question ' + i, created_at_ms: i,
    call_ref: i === 31 ? 'newest-turn' : 'old-' + i, proposals: [],
  }))
  let sent = false
  const fake = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_send') {
      sent = true
      return { bot, messages, next_before: null, pending: 'q-31' }
    }
    assert.equal(method, 'bot_get')
    return {
      bot,
      messages: sent ? messages.slice(2) : messages.slice(1, 31),
      next_before: sent ? 'q-2' : 'q-1', pending: null,
    }
  })
  store.setTransport(fake.transport)
  try {
    await flush()
    store.setDraftText(bot.bot_id, 'question 31')
    assert.ok(await store.sendMessage(bot.bot_id))
    await store.refreshThread(bot.bot_id)
    const state = store.getState().threads[bot.bot_id]
    assert.deepEqual(state.thread?.messages.map((m) => m.message_id), messages.slice(2).map((m) => m.message_id))
    assert.equal(state.replicaLagging, false)
  } finally {
    store.dispose()
  }
})

test('a disjoint refresh keeps a cursor to every turn received while offline', async () => {
  const store = createBotsStore({ pageSize: 2 })
  const bot = makeBot('bot-offline-gap')
  let count = 4
  const fake = createFakeTransport('net-gap', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    assert.equal(method, 'bot_get')
    const end = params.before ? Number(String(params.before).slice(1)) - 1 : count
    const start = Math.max(1, end - 1)
    const messages: BotThread['messages'] = []
    for (let i = start; i <= end; i++) {
      messages.push({ message_id: 'u' + i, role: 'user', content: 'question', created_at_ms: i * 2, proposals: [] })
      messages.push({ message_id: 'reply-u' + i, role: 'assistant', content: 'answer', created_at_ms: i * 2 + 1, proposals: [] })
    }
    return { bot, messages, next_before: start > 1 ? 'u' + start : null, pending: null }
  })
  store.setTransport(fake.transport)
  try {
    await flush()
    const id = bot.bot_id
    const thread = () => store.getState().threads[id].thread!
    await store.loadOlderMessages(id)
    assert.equal(thread().next_before, null)
    count = 7
    await store.refreshThread(id)
    await store.refreshThread(id)
    for (let i = 0; i < 4 && thread().next_before; i++) await store.loadOlderMessages(id)
    assert.equal(thread().next_before, null)
    assert.deepEqual(thread().messages.filter(m => m.role === 'user').map(m => m.message_id),
      ['u1', 'u2', 'u3', 'u4', 'u5', 'u6', 'u7'])
  } finally {
    store.dispose()
  }
})

test('a late reply and its proposal arrive on an older user turn with no prior proposal', async () => {
  const store = createBotsStore({ pageSize: 2, pollIntervalMs: 5000 })
  const bot = makeBot('bot-late')
  let resolved = false
  const fake = createFakeTransport('net-late', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    assert.equal(method, 'bot_get')
    const page = params.before ? [1, 2] : [3, 4]
    const messages: BotThread['messages'] = []
    for (const i of page) {
      messages.push({ message_id: 'u' + i, role: 'user', content: 'question', created_at_ms: 10 * i, proposals: [] })
      if (i > 1 || resolved) {
        messages.push({
          message_id: 'reply-u' + i, role: 'assistant', content: 'answer', created_at_ms: 10 * i + 1,
          proposals: i === 1 ? [{
            proposal_id: 'delayed', state: 'pending',
            draft: { title: 'Build', prompt: 'compile', cwd: '/repo', target_node: 'node-1', agent: 'codex' },
          }] : [],
        })
      }
    }
    return { bot, messages, next_before: params.before ? null : 'u3', pending: resolved ? null : 'u1' }
  })
  store.setTransport(fake.transport)
  try {
    await flush()
    await store.loadOlderMessages(bot.bot_id)
    assert.equal(store.getState().threads[bot.bot_id].thread?.messages.length, 7)
    resolved = true
    await store.refreshThread(bot.bot_id)
    const thread = store.getState().threads[bot.bot_id].thread
    assert.equal(thread?.pending, null)
    assert.equal(thread?.messages[1].message_id, 'reply-u1')
    assert.equal(thread?.messages[1].proposals[0].proposal_id, 'delayed')
    assert.equal(thread?.messages.length, 8)
  } finally {
    store.dispose()
  }
})

test('a button command keeps the composer draft through success, rejection and reconciliation', async () => {
  let next = 0
  const store = createBotsStore({ callRefFactory: () => `plan-${++next}` })
  const bot = makeBot('bot-plan')
  const work = { kind: 'run_plan', proposal_id: 'p1', revision: 'r1' } as const
  let failure: Error | null = null
  let messages: BotThread['messages'] = []
  const fake = createFakeTransport('network', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_send') {
      if (failure) throw failure
      messages = [...messages, { message_id: String(params.call_ref), call_ref: String(params.call_ref), role: 'user', content: String(params.content), created_at_ms: next, proposals: [] }]
    } else assert.equal(method, 'bot_get')
    return { bot, messages, next_before: null, pending: null }
  })
  const composer = () => store.getState().composers[bot.bot_id]!
  const sends = () => fake.calls.filter(c => c.method === 'bot_send').map(c => c.params)
  const run = () => store.sendMessage(bot.bot_id, work, '确认执行计划')
  try {
    store.setTransport(fake.transport)
    await flush()
    assert.ok(await run())
    assert.deepEqual(sends()[0], { bot_id: bot.bot_id, content: '确认执行计划', call_ref: 'plan-1', intent: 'chat', work })

    store.setDraftIntent(bot.bot_id, 'ticket')
    store.setDraftText(bot.bot_id, 'unsent')
    failure = new Error('rejected')
    assert.equal(await run(), null)
    assert.ok(composer().error)
    assert.equal(composer().text, 'unsent')

    failure = Object.assign(new Error('unknown'), { code: 'outcome_unknown' })
    assert.equal(await run(), null)
    failure = null
    assert.equal(await store.reconcileSend(bot.bot_id), 'not_found')
    assert.equal(await run(), null)
    assert.equal(sends().length, 3)
    assert.ok(await store.sendMessage(bot.bot_id))
    assert.deepEqual(sends()[3], sends()[2])
    assert.equal(sends()[3]!.intent, 'chat')
    assert.equal(composer().text, 'unsent')
    assert.equal(composer().intent, 'ticket')

    failure = Object.assign(new Error('unknown'), { code: 'outcome_unknown' })
    assert.equal(await run(), null)
    messages = [...messages, { message_id: 'plan-4', call_ref: 'plan-4', role: 'user', content: '确认执行计划', created_at_ms: 9, proposals: [] }]
    assert.equal(await store.reconcileSend(bot.bot_id), 'applied')
    assert.equal(composer().text, 'unsent')

    failure = null
    assert.ok(await store.sendMessage(bot.bot_id))
    assert.equal(sends().at(-1)!.content, 'unsent')
    assert.equal(composer().text, '')
  } finally {
    store.dispose()
  }
})

test('a report stays with its proposal when that turn slides out of the latest page', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1')
  const ticket = makeTicket({ state: 'finished', outcome: 'completed', finished_at_ms: 350 })
  const draft = { title: '部署检查', prompt: 'check', cwd: '/work', target_node: 'node-1', agent: 'codex', model: null }
  const message = (message_id: string, role: 'user' | 'assistant', created_at_ms: number): BotThread['messages'][number] =>
    ({ message_id, role, content: message_id, created_at_ms, proposals: [] })
  const turn = (n: number) => [
    message(`u-${n}`, 'user', n * 100),
    {
      ...message(`reply-u-${n}`, 'assistant', n * 100 + 1),
      proposals: n === 2
        ? [{ proposal_id: 'p-2', decision_ref: 'd-2', draft, state: 'linked' as const, ticket_id: ticket.ticket_id, ticket }]
        : [],
    },
  ]
  const report = message(`report-${ticket.ticket_id}`, 'assistant', 350)
  let slid = false
  const fake = createFakeTransport('net-1', async (method, params) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      if (params.before === 'u-2') return { bot, messages: turn(1), next_before: null, pending: null }
      if (params.before) throw new Error(`unexpected cursor ${params.before}`)
      return slid
        ? { bot, messages: [...turn(3), ...turn(4), ...turn(5)], next_before: 'u-3', pending: null }
        : { bot, messages: [...turn(2), ...turn(3), report, ...turn(4)], next_before: 'u-2', pending: null }
    }
    throw new Error(`unexpected ${method}`)
  })
  store.setTransport(fake.transport)
  await flush()
  await store.selectBot('bot-1')
  await store.loadOlderMessages('bot-1')
  const expected = ['u-1', 'reply-u-1', 'u-2', 'reply-u-2', 'u-3', 'reply-u-3', report.message_id, 'u-4', 'reply-u-4']
  const ids = () => store.getState().threads['bot-1']?.thread?.messages.map((m) => m.message_id)
  assert.deepEqual(ids(), expected)
  slid = true
  await store.refreshThread('bot-1', { background: true })
  assert.deepEqual(ids(), [...expected, 'u-5', 'reply-u-5'])
  store.dispose()
})

test('dispatching to an unreachable node explains why', async () => {
  const store = createBotsStore({ pollIntervalMs: 5000, subscribeDebounceMs: 10 })
  const bot = makeBot('bot-1')
  const draft = { title: '部署检查', prompt: 'check', cwd: '/work', target_node: 'node-2', agent: 'codex', model: null }
  const unreachable = '无法连接目标节点，工单未创建。请确认该节点在线后重试。'
  const fake = createFakeTransport('net-1', async (method) => {
    if (method === 'nodes') return { nodes: [] }
    if (method === 'bot_list') return { bots: [bot] }
    if (method === 'bot_get') {
      return {
        bot,
        messages: [
          { message_id: 'u-1', role: 'user', content: 'q', created_at_ms: 1, proposals: [] },
          { message_id: 'reply-u-1', role: 'assistant', content: 'a', created_at_ms: 2, proposals: [{ proposal_id: 'p-1', draft, state: 'pending' }] },
        ],
        next_before: null,
        pending: null,
      }
    }
    if (method === 'bot_decide') throw Object.assign(new Error(unreachable), { responded: true })
    throw new Error(`unexpected ${method}`)
  })
  store.setTransport(fake.transport)
  await flush()
  await store.selectBot('bot-1')
  await store.decideProposal('bot-1', 'p-1', 'dispatch', draft)
  const [decision] = Object.values(store.getState().proposalDecisions)
  assert.equal(decision?.error, unreachable)
  assert.equal(decision?.uncertain, false)
  store.dispose()
})
