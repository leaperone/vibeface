import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { dirname, extname, resolve } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext, Script } from 'node:vm'
import { JsxEmit, ModuleKind, transpileModule } from 'typescript'
import { completeHistory } from './history-fixture.ts'
import { answerId, questionInboxKey } from './questions.ts'
import { knownWorksLimit } from './records.ts'
import type { OutboxItem } from '../lib/outbox.ts'
import type { PendingMessage, WorkspaceCommand, WorkspaceDomainState } from './types.ts'

const network = 'a'.repeat(64)
const client = 'b'.repeat(64)
const entry = 'c'.repeat(64)
const conversationId = 'chat-1'
const bot = { bot_id: 'bot-1', conversation_id: conversationId, name: 'Bot', instructions: '', models: {}, skills: null, event_hash: 'bot-h' }
const settle = () => new Promise((done) => setImmediate(done))
const workspaceDir = fileURLToPath(new URL('./', import.meta.url))

function createHookHarness() {
  const values: unknown[] = []
  const effects = new Map<number, { dependencies?: readonly unknown[]; cleanup?: () => void }>()
  const memos = new Map<number, { value: unknown; dependencies?: readonly unknown[] }>()
  const afterRender: (() => void)[] = []
  let cursor = 0
  const same = (previous?: readonly unknown[], next?: readonly unknown[]) =>
    previous !== undefined && next !== undefined && previous.length === next.length && previous.every((value, index) => Object.is(value, next[index]))
  const react = {
    createContext: (value: unknown) => ({ value, Provider: ({ value: next, children }: { value: unknown; children: unknown }) => ({ value: next, children }) }),
    useContext: (context: { value: unknown }) => context.value,
    useState(initial: unknown) {
      const index = cursor++
      if (!(index in values)) values[index] = typeof initial === 'function' ? initial() : initial
      return [values[index], (next: unknown) => {
        values[index] = typeof next === 'function' ? next(values[index]) : next
      }]
    },
    useRef(initial: unknown) {
      const index = cursor++
      if (!(index in values)) values[index] = { current: initial }
      return values[index]
    },
    useMemo(read: () => unknown, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = memos.get(index)
      if (!previous || !same(previous.dependencies, dependencies)) {
        const value = read()
        memos.set(index, { value, dependencies: dependencies?.slice() })
        return value
      }
      return previous.value
    },
    useCallback(callback: unknown, dependencies?: readonly unknown[]) {
      return react.useMemo(() => callback, dependencies)
    },
    useEffect(run: () => (() => void) | void, dependencies?: readonly unknown[]) {
      const index = cursor++
      const previous = effects.get(index)
      if (!previous || !same(previous.dependencies, dependencies)) {
        afterRender.push(() => {
          previous?.cleanup?.()
          effects.set(index, { dependencies: dependencies?.slice(), cleanup: run() ?? undefined })
        })
      }
    },
  }
  return {
    react,
    flushEffects() {
      for (const run of afterRender.splice(0)) run()
    },
    resetCursor() {
      cursor = 0
    },
    unmount() {
      for (const effect of effects.values()) effect.cleanup?.()
      effects.clear()
      memos.clear()
    },
  }
}

function loadContextModule(react: Record<string, unknown>) {
  const sandbox = createContext({
    URL, URLSearchParams, TextEncoder, TextDecoder, Uint8Array, Error, JSON, Promise,
    crypto: globalThis.crypto,
    setTimeout, clearTimeout, setInterval, clearInterval,
    console,
  })
  const modules = new Map<string, { exports: Record<string, unknown> }>()
  const load = (filename: string): Record<string, unknown> => {
    const cached = modules.get(filename)
    if (cached) return cached.exports
    const module = { exports: {} }
    modules.set(filename, module)
    const compiled = transpileModule(readFileSync(filename, 'utf8'), {
      compilerOptions: { module: ModuleKind.CommonJS, jsx: JsxEmit.ReactJSX },
    }).outputText
    new Script(`(function (exports, require, module) {\n${compiled}\n})`, { filename }).runInContext(sandbox)(
      module.exports,
      (specifier: string) => {
        if (specifier === 'react') return react
        if (specifier === 'react/jsx-runtime') return { jsx: (type: unknown, props: Record<string, unknown>) => ({ type, props }), jsxs: (type: unknown, props: Record<string, unknown>) => ({ type, props }) }
        if (!specifier.startsWith('.')) return createRequire(filename)(specifier)
        const base = resolve(dirname(filename), specifier)
        const resolved = extname(base) ? base : [`${base}.ts`, `${base}.tsx`].find((candidate) => { try { readFileSync(candidate); return true } catch { return false } })!
        return load(resolved)
      },
      module,
    )
    return module.exports
  }
  return load(resolve(workspaceDir, 'context.tsx')) as {
    WorkspaceProvider: (props: Record<string, unknown>) => { props: { value: Record<string, any> } }
  }
}

function makeWork(workId: string, extra: Record<string, unknown> = {}) {
  return {
    work_id: workId,
    conversation_id: conversationId,
    target: null,
    source_events: [`src-${workId}`],
    dispatcher: entry,
    call_ref: 'dispatch',
    continues: null,
    parent: null,
    thread: null,
    phase: null,
    dispatched_at_ms: 0,
    finished_at_ms: null,
    trigger: 't',
    target_node: entry,
    cwd: '/repo',
    title: workId,
    prompt: 'prompt',
    state: 'running',
    summary: '',
    outcome: null,
    result_text: '',
    failure_reason: null,
    kind: 'codex',
    resolved: { provider: 'codex', model: null },
    ...extra,
  }
}

function makeQuestion(questionId: string, extra: Record<string, unknown> = {}) {
  return {
    question_id: questionId,
    conversation_id: conversationId,
    target: { kind: 'bot_main', bot_id: bot.bot_id },
    bot: { bot_id: bot.bot_id, name: bot.name },
    severity: 'info',
    text: `Question ${questionId}`,
    choices: [{ label: '继续' }],
    about: { node: entry, agent: 'codex', session_id: 's', cwd: '/repo', summary: '' },
    author: entry,
    created_at_ms: 1,
    answer: null,
    closed: null,
    ...extra,
  }
}

async function mountWorkspace(platformExtra: Record<string, unknown> = {}) {
  const hooks = createHookHarness()
  const { WorkspaceProvider } = loadContextModule(hooks.react)
  const storage = new Map<string, string>()
  const outboxItems = new Map<string, OutboxItem>()
  let generation = 1
  let domain: WorkspaceDomainState = {
    channels: [{ channel_id: 'ch-1', title: '频道', purpose: '', members: [bot.bot_id], coordinator_bot: bot.bot_id, coordinator_node: entry, owner_epoch: 1, revision: 1, event_hash: 'ch-h', created_at_ms: 1 }],
    tasks: [],
    assignments: [],
    inputs: [],
    coverage: { limit: 128, truncated: false },
  }
  let openQuestions: Record<string, unknown>[] = []
  let dismissedFromServer: { conversation_id: string; question_id: string }[] = []
  let conversationQuestions: Record<string, unknown>[] = []
  let notificationsFromServer: Record<string, unknown>[] = []
  let writeStateFromServer: { state: 'writable' | 'aligning' | 'read_only' | 'forked'; conflicts: unknown[] } = { state: 'writable', conflicts: [] }
  let botsGate: Promise<void> | null = null
  let signGate: Promise<void> | null = null
  const createdTaskIds: string[] = []
  const answeredQuestionIds: string[] = []
  const submittedMessages: Record<string, unknown>[] = []

  const sign = (payload: string) => createHash('sha256').update(payload).digest('hex').repeat(2)
  const makeConnection = (gen: number) => ({
    generation: gen,
    replay: false,
    isCurrent: () => gen === generation,
    principal: { network_id: network, device_id: client, source: 'membership', can_manage: true, epoch: 1 },
    info: { device_id: entry, name: 'Node' },
    entry: { device_id: entry },
    subscribe: () => () => {},
    request: async (method: string) => {
      if (method === 'write_state') return writeStateFromServer
      throw new Error(`unexpected request ${method}`)
    },
    rpc: async (method: string, params: Record<string, unknown> = {}) => {
      if (method === 'nodes') return { nodes: [{ device_id: entry, name: 'Node', online: true, local: true, revoked: false, capabilities: { manager: 'codex', manager_state: 'ready', relay: false, roots: ['/repo'] } }] }
      if (method === 'notifications') return { notifications: notificationsFromServer }
      if (method === 'bots') {
        if (botsGate) await botsGate
        return { bots: [bot], primary: conversationId }
      }
      if (method === 'questions') return { questions: openQuestions, dismissed_questions: dismissedFromServer }
      if (method === 'open_works') return { works: [] }
      if (method === 'conversation') return {
        history_authority: 'authority',
        history: completeHistory(),
        conversation: { conversation_id: conversationId, title: '', owner: entry, owner_epoch: 1 },
        messages: [],
        works: [],
        deliveries: [],
        scheduler: { jobs: [], scope_jobs: [], unanswered: [] },
        checks: [],
        local_node: entry,
        changes: [],
        overwritten: [],
        bot_settings: { skills: [], schedules: [], memory: [], memory_conflicts: [], memory_sync_conflicts: { items: [], has_more: false } },
        sent: [],
        sent_coverage: { scope: 'main', omitted: 0 },
        questions: conversationQuestions,
        sessions: [],
      }
      if (method === 'workspace_state') return domain
      if (method === 'work_detail') {
        const workId = String(params.work_id)
        return { work: makeWork(workId), subagents: [], coverage: { source: 'shared_history', complete: false } }
      }
      if (method === 'scope_context') {
        return { conversation_id: params.conversation_id, target: params.target, available: false, context: null, reason: 'none' }
      }
      if (method === 'answer') {
        answeredQuestionIds.push(String(params.question_id))
        return { status: 'answered', message: { message_id: answerId(String(params.question_id)), text: String(params.text) } }
      }
      if (method === 'dismiss_question') {
        return { ok: true }
      }
      if (method === 'workspace_command') {
        const command = params.command as WorkspaceCommand
        if (command.kind === 'create_task') {
          createdTaskIds.push(command.task_id)
          const event = 'd'.repeat(64)
          domain = {
            ...domain,
            tasks: [...domain.tasks, { ...command, root_task_id: command.task_id, revision: 1, action: 'continue', request_event: event, event_hash: event, created_at_ms: 1, updated_at_ms: 1, state: 'not_started' }],
          }
          return { ...domain, command_id: params.command_id, event_hash: event, duplicate: false }
        }
        return { ...domain, command_id: params.command_id, event_hash: 'e'.repeat(64), duplicate: false }
      }
      if (method === 'message') {
        submittedMessages.push(params)
        return { accepted: true, message_id: params.message_id, target: params.target, queued: true }
      }
      throw new Error(`unexpected rpc ${method}`)
    },
  })

  let connection = makeConnection(generation)
  const platform = {
    storage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => { storage.set(key, value) },
    },
    outbox: {
      all: async () => [...outboxItems.values()],
      put: async (item: OutboxItem) => { outboxItems.set(item.key, item) },
      delete: async (key: string) => { outboxItems.delete(key) },
    },
    secure: {
      attestationPayload: (net: string, scope: string, body: string) => `attestation|${net}|${scope}|${body}`,
      verify: (_deviceId: string, _purpose: string, payload: string, signature: string) => {
        if (signature !== sign(payload)) throw new Error('bad signature')
      },
    },
    transport: {
      signClient: async (_purpose: string, payload: string) => {
        if (signGate) await signGate
        return sign(payload)
      },
    },
    notifier: {
      name: '通知',
      permission: async () => 'granted',
      request: async () => 'granted',
      show: () => {},
    },
    foreground: () => true,
    onForeground: () => () => {},
    ...platformExtra,
  }

  const render = () => {
    hooks.resetCursor()
    const tree = WorkspaceProvider({ platform, connection, children: null })
    hooks.flushEffects()
    return tree.props.value
  }

  render()
  for (let i = 0; i < 6; i += 1) { await settle(); render() }

  return {
    render,
    setDomain(next: WorkspaceDomainState) { domain = next },
    setQuestions(open: Record<string, unknown>[], dismissed: { conversation_id: string; question_id: string }[] = [], inConversation: Record<string, unknown>[] = open) {
      openQuestions = open
      dismissedFromServer = dismissed
      conversationQuestions = inConversation
    },
    setNotifications(items: Record<string, unknown>[]) { notificationsFromServer = items },
    setWriteState(state: 'writable' | 'aligning' | 'read_only' | 'forked') { writeStateFromServer = { state, conflicts: [] } },
    setBotsGate(gate: Promise<void> | null) { botsGate = gate },
    setSignGate(gate: Promise<void> | null) { signGate = gate },
    submittedMessages,
    reconnect() {
      generation += 1
      connection = makeConnection(generation)
      render()
    },
    createdTaskIds,
    answeredQuestionIds,
    unmount: hooks.unmount,
  }
}

test('WorkspaceProvider bounds knownWorks with LRU eviction and clears it on non-replaying reconnect', async () => {
  const ws = await mountWorkspace()
  try {
    for (let index = 0; index < knownWorksLimit + 3; index += 1) {
      await ws.render().readWork({ conversation_id: conversationId, work_id: `work-${index}` })
    }
    await assert.rejects(
      ws.render().readScopeContext({ target: { kind: 'work', work_id: 'work-0' } }),
      /还没读取这个输入目标/,
      'evicted oldest work is no longer resolved from knownWorks',
    )
    const kept = await ws.render().readScopeContext({ target: { kind: 'work', work_id: `work-${knownWorksLimit + 2}` } })
    assert.equal(kept.conversation_id, conversationId)

    ws.reconnect()
    for (let i = 0; i < 6; i += 1) { await settle(); ws.render() }
    await assert.rejects(
      ws.render().readScopeContext({ target: { kind: 'work', work_id: `work-${knownWorksLimit + 2}` } }),
      /还没读取这个输入目标/,
      'non-replaying reconnect clears knownWorks',
    )
  } finally { ws.unmount() }
})

test('WorkspaceProvider prunes answered and dismissedQuestions on refresh and clears them on reconnect', async () => {
  const ws = await mountWorkspace()
  try {
    const q1 = makeQuestion('q-1')
    const q2 = makeQuestion('q-2')
    ws.setQuestions([q1, q2], [{ conversation_id: conversationId, question_id: 'q-2' }])
    await ws.render().refresh()
    ws.render()

    await ws.render().answer(ws.render().questions[0], '继续')
    ws.render()
    assert.equal(ws.render().answered['q-1'], '继续')
    assert.equal(ws.render().dismissedQuestions.has(questionInboxKey(conversationId, 'q-2')), true)

    // Still open on server -> both stay retained
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().answered['q-1'], '继续')
    assert.equal(ws.render().dismissedQuestions.has(questionInboxKey(conversationId, 'q-2')), true)

    // Server marks q-1 answered and q-2 closed -> both are pruned
    ws.setQuestions([], [{ conversation_id: conversationId, question_id: 'q-2' }], [
      makeQuestion('q-1', { answer: { message_id: 'a-q-1', text: '继续', author: client, created_at_ms: 2 } }),
      makeQuestion('q-2', { closed: 'request_lost' }),
    ])
    await ws.render().refresh()
    ws.render()
    assert.deepEqual(Object.keys(ws.render().answered), [])
    assert.equal(ws.render().dismissedQuestions.size, 0)

    // Non-replaying reconnect clears answered and dismissedQuestions even before refresh completes
    const q3 = makeQuestion('q-3')
    ws.setQuestions([q3], [])
    await ws.render().refresh()
    ws.render()
    await ws.render().answer(ws.render().questions[0], '好的')
    await ws.render().dismissQuestion(ws.render().questions[0])
    ws.render()
    assert.equal(ws.render().answered['q-3'], '好的')
    assert.equal(ws.render().dismissedQuestions.has(questionInboxKey(conversationId, 'q-3')), true)

    ws.setQuestions([], [])
    ws.reconnect()
    ws.render()
    assert.deepEqual(Object.keys(ws.render().answered), [])
    assert.equal(ws.render().dismissedQuestions.size, 0)
  } finally { ws.unmount() }
})

test('WorkspaceProvider cleans up unsaved channelTasks entries when sendMessage fails before enqueue', async () => {
  const ws = await mountWorkspace()
  try {
    let failedTaskId: string | undefined
    await assert.rejects(
      ws.render().sendMessage('failed channel send', [], [], {
        target: { kind: 'channel_member', channel_id: 'ch-1', bot_id: bot.bot_id },
        onPrepared: (prepared: { target: { kind: string; task_id?: string } }) => {
          failedTaskId = prepared.target.task_id
          throw new Error('prepare aborted before enqueue')
        },
      }),
      /prepare aborted before enqueue/,
    )
    assert.ok(failedTaskId, 'first failed send allocated a local task id')
    ws.render()

    let savedMessage: PendingMessage | undefined
    await ws.render().sendMessage('second channel send', [], [], {
      target: { kind: 'channel_member', channel_id: 'ch-1', bot_id: bot.bot_id },
      onSaved: (saved: PendingMessage) => { savedMessage = saved },
    })
    for (let i = 0; i < 40 && !ws.createdTaskIds.length; i += 1) { await new Promise((done) => setTimeout(done, 5)); ws.render() }
    assert.ok(savedMessage && savedMessage.target.kind === 'channel_task')
    assert.notEqual(savedMessage.target.task_id, failedTaskId, 'failed unsaved localTask is deleted instead of reused')
    assert.equal(ws.createdTaskIds.length, 1)
    assert.equal(ws.createdTaskIds[0], savedMessage.target.task_id)
  } finally { ws.unmount() }
})

test('WorkspaceProvider replaces stale workspaceState items on unscoped full snapshot', async () => {
  const ws = await mountWorkspace()
  try {
    ws.setDomain({
      channels: [{ channel_id: 'ch-1', title: '频道', purpose: '', members: [bot.bot_id], coordinator_bot: bot.bot_id, coordinator_node: entry, owner_epoch: 1, revision: 1, event_hash: 'ch-h', created_at_ms: 1 }],
      tasks: [{ task_id: 't-old', root_task_id: 't-old', owner_bot: bot.bot_id, title: '旧任务', request: 'old', expected_result: '', source_events: [], dependencies: [], reply_only: false, revision: 1, action: 'continue', request_event: 'req', event_hash: 'ev-1', created_at_ms: 1, updated_at_ms: 1, state: 'completed' }],
      assignments: [],
      inputs: [],
      coverage: { limit: 128, truncated: false },
    })
    await ws.render().readWorkspaceState()
    ws.render()
    assert.deepEqual(ws.render().workspaceState?.tasks.map((item: { task_id: string }) => item.task_id), ['t-old'])

    ws.setDomain({
      channels: [],
      tasks: [{ task_id: 't-new', root_task_id: 't-new', owner_bot: bot.bot_id, title: '新任务', request: 'new', expected_result: '', source_events: [], dependencies: [], reply_only: false, revision: 1, action: 'continue', request_event: 'req', event_hash: 'ev-2', created_at_ms: 2, updated_at_ms: 2, state: 'not_started' }],
      assignments: [],
      inputs: [],
      coverage: { limit: 128, truncated: false },
    })
    await ws.render().readWorkspaceState()
    ws.render()
    assert.deepEqual(ws.render().workspaceState?.channels, [])
    assert.deepEqual(ws.render().workspaceState?.tasks.map((item: { task_id: string }) => item.task_id), ['t-new'])
  } finally { ws.unmount() }
})

test('WorkspaceProvider prunes acknowledged notification IDs from fresh while retaining question markers', async () => {
  const ws = await mountWorkspace({ explicitMessageRead: true })
  try {
    ws.setNotifications([
      { notification_id: 'n-1', conversation_id: conversationId, target: { kind: 'bot_main', bot_id: bot.bot_id }, kind: 'manager_response', text: 'reply 1' },
      { notification_id: 'n-2', conversation_id: conversationId, target: { kind: 'bot_main', bot_id: bot.bot_id }, kind: 'manager_response', text: 'reply 2' },
    ])
    ws.setQuestions([makeQuestion('q-1')])
    ws.render().setView('chat')
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().fresh.has('n-1'), true)
    assert.equal(ws.render().fresh.has('n-2'), true)
    assert.equal(ws.render().fresh.has('question:q-1'), true)

    // n-1 is acknowledged on server; n-3 arrives
    ws.setNotifications([
      { notification_id: 'n-2', conversation_id: conversationId, target: { kind: 'bot_main', bot_id: bot.bot_id }, kind: 'manager_response', text: 'reply 2' },
      { notification_id: 'n-3', conversation_id: conversationId, target: { kind: 'bot_main', bot_id: bot.bot_id }, kind: 'manager_response', text: 'reply 3' },
    ])
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().fresh.has('n-1'), false, 'acknowledged notification ID is pruned from fresh')
    assert.equal(ws.render().fresh.has('n-2'), true)
    assert.equal(ws.render().fresh.has('n-3'), true)
    assert.equal(ws.render().fresh.has('question:q-1'), true, 'question marker is retained')
  } finally { ws.unmount() }
})

test('WorkspaceProvider queues local bot_main text during aligning without flushing until writable, and blocks read_only/forked', async () => {
  const ws = await mountWorkspace()
  try {
    ws.setWriteState('aligning')
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().canSaveMessages, false)
    assert.equal(ws.render().canQueueLocalMainMessages, true)

    let saved: PendingMessage | undefined
    assert.equal(await ws.render().queueLocalMainMessage({
      conversation_id: conversationId,
      bot_id: bot.bot_id,
      text: '同步期间先排队',
      onSaved: (item: PendingMessage) => { saved = item },
    }), true)
    for (let i = 0; i < 6; i += 1) { await settle(); ws.render() }
    assert.ok(saved)
    assert.equal(saved.delivery, 'saved')
    assert.equal(ws.submittedMessages.length, 0, 'queued messages must not be transmitted while aligning')
    assert.equal(ws.render().pendingMessages.some((item: PendingMessage) => item.message_id === saved!.message_id && item.delivery === 'saved'), true)

    // Transition to read_only -> local queuing is blocked and nothing flushes
    ws.setWriteState('read_only')
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().canQueueLocalMainMessages, false)
    await assert.rejects(
      ws.render().queueLocalMainMessage({ conversation_id: conversationId, bot_id: bot.bot_id, text: '只读不能排队' }),
      /只读/,
    )
    for (let i = 0; i < 6; i += 1) { await settle(); ws.render() }
    assert.equal(ws.submittedMessages.length, 0, 'queued messages must not flush while read_only')

    // Transition to writable -> previously queued message flushes cleanly
    ws.setWriteState('writable')
    await ws.render().refresh()
    for (let i = 0; i < 12 && ws.submittedMessages.length === 0; i += 1) { await settle(); ws.render() }
    assert.equal(ws.submittedMessages.length, 1)
    assert.equal(ws.submittedMessages[0].message_id, saved.message_id)
    assert.equal(ws.submittedMessages[0].text, '同步期间先排队')
  } finally { ws.unmount() }
})

test('queued superseding Bot input defers approval answers until writable', async () => {
  const ws = await mountWorkspace()
  try {
    ws.setWriteState('aligning')
    ws.setQuestions([makeQuestion('q-align')])
    await ws.render().refresh()
    ws.render()
    assert.equal(ws.render().writeState.state, 'aligning')
    assert.equal(await ws.render().sendMessage('先排队并忽略审批', [], [], {
      target: { kind: 'bot_main', bot_id: bot.bot_id },
      conversation_id: conversationId,
      supersede: true,
    }), true)
    assert.deepEqual(ws.answeredQuestionIds, [], 'aligning only stores the answer locally')
    assert.equal(ws.render().pendingAnswers.length, 1, 'aligning keeps a durable answer pending')

    ws.setWriteState('read_only')
    await ws.render().refresh()
    ws.render()
    ws.setWriteState('writable')
    await ws.render().refresh()
    for (let i = 0; i < 16 && ws.answeredQuestionIds.length === 0; i += 1) { await settle(); ws.render() }
    assert.deepEqual(ws.answeredQuestionIds, ['q-align'])
  } finally { ws.unmount() }
})

test('WorkspaceProvider queues local bot_main text before initial refresh finishes without UnconfirmedInputTargetError and rejects mid-flight read_only', async () => {
  const ws = await mountWorkspace()
  try {
    let releaseBots!: () => void
    ws.setBotsGate(new Promise<void>((resolve) => { releaseBots = resolve }))
    ws.reconnect()
    await settle()
    ws.render()
    assert.equal(ws.render().canSaveMessages, false)
    assert.equal(ws.render().canQueueLocalMainMessages, true)

    let saved: PendingMessage | undefined
    assert.equal(await ws.render().queueLocalMainMessage({
      conversation_id: conversationId,
      bot_id: bot.bot_id,
      text: '首读未完成先排队',
      onSaved: (item: PendingMessage) => { saved = item },
    }), true)
    for (let i = 0; i < 6; i += 1) { await settle(); ws.render() }
    assert.ok(saved)
    assert.equal(ws.render().error, null, 'queuing before initial refresh must not surface UnconfirmedInputTargetError')
    assert.equal(ws.submittedMessages.length, 0)

    ws.setBotsGate(null)
    releaseBots()
    for (let i = 0; i < 16 && ws.submittedMessages.length === 0; i += 1) { await settle(); ws.render() }
    assert.equal(ws.submittedMessages.length, 1)
    assert.equal(ws.submittedMessages[0].message_id, saved.message_id)

    // Mid-flight writeState transition to read_only during signClient rejects cleanly without enqueuing
    ws.setWriteState('aligning')
    await ws.render().refresh()
    ws.render()
    let releaseSign!: () => void
    ws.setSignGate(new Promise<void>((resolve) => { releaseSign = resolve }))
    const pendingSave = ws.render().queueLocalMainMessage({
      conversation_id: conversationId,
      bot_id: bot.bot_id,
      text: '签名前变只读',
    })
    await settle()
    ws.setWriteState('read_only')
    await ws.render().refresh()
    ws.render()
    ws.setSignGate(null)
    releaseSign()
    await assert.rejects(pendingSave, /只读/)
    assert.equal(ws.render().pendingMessages.some((item: PendingMessage) => item.text === '签名前变只读'), false)
  } finally { ws.unmount() }
})
