import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotProfile, BotThread } from './bots.ts'
import { createBotsStore, type BotsTransport } from './bots-store.ts'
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
      if (failSend) throw new Error('request timed out')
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
