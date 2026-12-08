import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { createContext } from 'node:vm'
import { accessOf } from '@vibeface/client/identity/access.ts'
import { connectionPath } from '@vibeface/client/lib/entrances.ts'
import { warmReconnect, type Link } from '@vibeface/client/lib/link.ts'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { OutboxCorruptError, outboxCorruptNotice, type OutboxItem } from '@vibeface/client/lib/outbox.ts'
import { parsePendingMessage } from '@vibeface/client/workspace/model.ts'
import { inputSequences, queueLocalMainMessage } from '@vibeface/client/workspace/local-message-queue.ts'
import * as workspaceLabels from '@vibeface/client/workspace/labels.ts'
import { networkKey, storageOf } from '@vibeface/client/workspace/storage.ts'
import { hookHarness, moduleLoader } from '../../../app/src/lib/test-harness.ts'
import { decodeLastSeen, displayLastSeen, projectLastSeen } from '../data/last-seen.ts'
import type { Workspace } from '../data/types.ts'

const networkId = 'a'.repeat(64)
const deviceId = 'b'.repeat(64)
const entryId = 'c'.repeat(64)
const conversationId = 'chat-1'
const botId = 'bot-1'
const settle = () => new Promise<void>(resolve => setImmediate(resolve))

type Element = { type: unknown; key?: string; props: Record<string, unknown> }
const jsx = (type: unknown, props: Element['props'], key?: string): Element => ({ type, props, key })
const ui = new Proxy({}, { get: (_target, name) => String(name) })

function offlineFixture() {
  const hooks = hookHarness(true)
  const storageMap = new Map<string, string>()
  const outboxItems = new Map<string, OutboxItem>()
  let failOutboxRead = false
  let signGate: Promise<void> | null = null
  let putHook: (() => void) | null = null
  const sign = (payload: string) => createHash('sha256').update(payload).digest('hex').repeat(2)
  const scope = { network_id: networkId, device_id: deviceId, entry_device_id: entryId }
  const seenSnapshot = projectLastSeen(
    scope,
    'Mac',
    [{ bot_id: botId, conversation_id: conversationId, name: 'Bot', instructions: '', models: {}, skills: null, avatar: null, avatar_version: null, event_hash: 'h1', last_message: null, busy: null }],
    conversationId,
    [
      { device_id: entryId, name: 'Mac', kind: 'node', admin: false, online: true, current: false, entry: true, bot: 'ready' },
      { device_id: deviceId, name: 'Phone', kind: 'client', admin: true, online: true, current: true, entry: false, bot: null },
    ],
  )
  storageMap.set('vibeface.last-seen', JSON.stringify(seenSnapshot))

  const mobilePlatform = {
    storage: {
      getItem: (key: string) => storageMap.get(key) ?? null,
      setItem: (key: string, value: string) => { storageMap.set(key, value) },
    },
    outbox: {
      all: async () => {
        if (failOutboxRead) throw new OutboxCorruptError()
        return [...outboxItems.values()]
      },
      put: async (item: OutboxItem) => {
        outboxItems.set(item.key, item)
        putHook?.()
      },
      delete: async (key: string) => { outboxItems.delete(key) },
    },
    secure: {
      attestationPayload: (net: string, s: string, body: string) => `attestation|${net}|${s}|${body}`,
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
    onForeground: () => () => {},
  }

  const device = {
    ready: null as unknown,
    identity: { deviceId },
    phase: 'reconnecting' as string,
    link: { kind: 'offline', attempt: 1, retryInMs: 1000, reason: 'closed' } as Link,
    entries: [{ kind: 'gateway', address: 'https://mac.example.com', device_id: entryId }],
    entry: { kind: 'gateway', address: 'https://mac.example.com', device_id: entryId },
    entrances: [],
    directory: null,
    recovery: null,
    recovered: false,
    joining: null,
    retryAt: null,
    displayScope: scope,
    entryName: () => 'Mac',
    connectionGeneration: () => 1,
    join: async () => {},
    cancelJoin: () => {},
    leave: async () => {},
  }

  const cached = {
    localConversations: {
      read: () => undefined,
      keys: () => [] as string[],
    },
    cachedConversation: (_record: unknown, _pending: unknown, blocked: string | null) => ({
      origin: { kind: 'cache', savedAt: 1 }, messages: [], before: new Map(), rest: [], answers: new Map(), hidden: new Set(),
      unread: null, replying: false, presence: null, stoppable: false, blocked,
    }),
    pendingOnlyConversation: (id: string, pending: readonly ReturnType<typeof parsePendingMessage>[], blocked: string | null) => {
      const own = pending.filter(item => item.conversation_id === id && item.target.kind === 'bot_main')
      if (!own.length) return undefined
      return {
        origin: { kind: 'cache', savedAt: own[0].created_at_ms },
        messages: own.map(item => ({ message_id: item.message_id, event_hash: item.message_id, role: 'user', text: item.text, created_at_ms: item.created_at_ms, state: 'sending' })),
        before: new Map(), rest: [], answers: new Map(), hidden: new Set(),
        unread: null, replying: false, presence: null, stoppable: false, blocked,
      }
    },
  }

  const load = moduleLoader(createContext({ JSON, Promise, Map, Set, Array, Object, Error, Boolean, Number, String, Proxy, Date }), (specifier) => {
    if (specifier === 'react') return hooks.react
    if (specifier === 'react/jsx-runtime') return { jsx, jsxs: jsx }
    if (specifier === '@vibeface/client/identity/context.tsx') return { useDevice: () => device, DeviceProvider: 'DeviceProvider' }
    if (specifier === '@vibeface/client/identity/access.ts') return { accessOf }
    if (specifier === '@vibeface/client/lib/entrances.ts') return { connectionPath }
    if (specifier === '@vibeface/client/lib/link.ts') return { warmReconnect }
    if (specifier === '@vibeface/client/lib/node.ts') return { entryAddress: () => 'https://mac.example.com', messageOf }
    if (specifier === '@vibeface/client/lib/outbox.ts') return { OutboxCorruptError, outboxCorruptNotice }
    if (specifier === '@vibeface/client/workspace/model.ts') return { parsePendingMessage, botReadiness: () => 'ready' }
    if (specifier === '@vibeface/client/workspace/local-message-queue.ts') return { inputSequences, queueLocalMainMessage }
    if (specifier === '@vibeface/client/workspace/labels.ts') return workspaceLabels
    if (specifier === '@vibeface/client/workspace/storage.ts') return { networkKey, storageOf }
    if (specifier === '@/platform') return { mobilePlatform }
    if (specifier === './last-seen') return { decodeLastSeen, displayLastSeen, projectLastSeen }
    if (specifier === './cached') return cached
    if (specifier === './context') return { WorkspaceProvider: 'WorkspaceProvider' }
    if (specifier === 'expo-router') return { useRouter: () => ({ push() {} }) }
    return ui
  }, filename => readFileSync(filename, 'utf8') + (filename.endsWith('/data/live.tsx') ? '\nexport { Offline, localTabs }' : ''))

  const live = load(fileURLToPath(new URL('../data/live.tsx', import.meta.url)))
  const render = (): Workspace => {
    hooks.reset()
    const tree = Reflect.apply(live.Offline as (props: object) => Element, undefined, [{ children: null }])
    for (const run of hooks.afterRender.splice(0)) run()
    return tree.props.value as Workspace
  }
  return {
    render,
    device,
    storageMap,
    outboxItems,
    localTabs: live.localTabs as { leader(): boolean; post(message: unknown): void; listen(listener: (message: unknown) => void): () => void },
    setFailOutboxRead(next: boolean) { failOutboxRead = next },
    setSignGate(gate: Promise<void> | null) { signGate = gate },
    setPutHook(hook: (() => void) | null) { putHook = hook },
  }
}

test('Offline queues plain bot_main text locally, updates uncached conversation immediately, and rejects attachments or new_task', async () => {
  const app = offlineFixture()
  app.render()
  await settle()
  let workspace = app.render()
  assert.deepEqual({ ...workspace.mainSendMode }, { kind: 'queue_main_text', reason: 'offline' })
  assert.equal(workspace.conversations[conversationId], undefined, 'uncached conversation stays absent before any offline send')

  // Reject attachments, new_task and non-bot_main targets while offline
  await assert.rejects(
    workspace.actions.send(conversationId, '带附件', [{ name: 'a.txt', arrayBuffer: async () => new ArrayBuffer(3) }], { target: { kind: 'bot_main', bot_id: botId }, intent: 'continue' }),
    /附件/,
  )
  await assert.rejects(
    workspace.actions.send(conversationId, '新任务 写报告', [], { target: { kind: 'bot_main', bot_id: botId }, intent: 'new_task' }),
    /新任务/,
  )
  await assert.rejects(
    workspace.actions.send(conversationId, '例行补充', [], { target: { kind: 'routine', bot_id: botId, trigger: 'daily' }, intent: 'continue' }),
    /这个目标/,
  )
  assert.equal(app.outboxItems.size, 0)

  let savedId = ''
  await workspace.actions.send(conversationId, '离线先发这一条', [], {
    target: { kind: 'bot_main', bot_id: botId },
    intent: 'continue',
    onSaved: (input) => { savedId = input.message_id },
  })
  assert.ok(savedId)
  assert.equal(app.outboxItems.size, 1)

  workspace = app.render()
  const chat = workspace.conversations[conversationId]
  assert.ok(chat, 'newly queued offline message materializes the chat immediately')
  assert.equal(chat.blocked, null)
  assert.equal(chat.messages.length, 1)
  assert.equal(chat.messages[0].message_id, savedId)
  assert.equal(chat.messages[0].text, '离线先发这一条')
  assert.equal(chat.messages[0].state, 'sending')
})

test('Offline blocks sending when device is removed or outbox read fails', async () => {
  const app = offlineFixture()
  app.setFailOutboxRead(true)
  app.render()
  await settle()
  let workspace = app.render()
  assert.equal(workspace.mainSendMode.kind, 'blocked')
  await assert.rejects(workspace.actions.send(conversationId, '损坏不能发', []), /损坏/)

  const removedApp = offlineFixture()
  removedApp.device.phase = 'removed'
  removedApp.render()
  await settle()
  workspace = removedApp.render()
  assert.equal(workspace.mainSendMode.kind, 'blocked')
  await assert.rejects(workspace.actions.send(conversationId, '已移除不能发', []), /还没连上/)

  const corruptSeqApp = offlineFixture()
  corruptSeqApp.storageMap.set(`vibeface.${networkKey(`input-sequences.${deviceId}`, networkId)}`, JSON.stringify({ bad: -1 }))
  corruptSeqApp.render()
  await settle()
  workspace = corruptSeqApp.render()
  assert.equal(workspace.mainSendMode.kind, 'blocked')
  await assert.rejects(workspace.actions.send(conversationId, '序列损坏不能发', []), /损坏/)
})

test('Offline sorts queued messages by created_at_ms and sequence regardless of store key order and aborts if device reconnects mid-sign', async () => {
  const app = offlineFixture()
  app.render()
  await settle()
  let workspace = app.render()

  await workspace.actions.send(conversationId, '第一条', [], { target: { kind: 'bot_main', bot_id: botId }, intent: 'continue' })
  await workspace.actions.send(conversationId, '第二条', [], { target: { kind: 'bot_main', bot_id: botId }, intent: 'continue' })
  // Reverse Map insertion order to simulate arbitrary MMKV key order on reload.
  const reversed = [...app.outboxItems.entries()].reverse()
  app.outboxItems.clear()
  for (const [k, v] of reversed) app.outboxItems.set(k, v)
  await workspace.actions.send(conversationId, '第三条', [], { target: { kind: 'bot_main', bot_id: botId }, intent: 'continue' })
  workspace = app.render()
  assert.deepEqual(workspace.conversations[conversationId]?.messages.map(m => m.text), ['第一条', '第二条', '第三条'])

  // If device reconnects (ready becomes non-null) while signClient is in flight, guard rejects without enqueue or onSaved.
  let releaseSign!: () => void
  app.setSignGate(new Promise<void>(resolve => { releaseSign = resolve }))
  let savedCount = 0
  const inFlight = workspace.actions.send(conversationId, '切换中不应落盘', [], {
    target: { kind: 'bot_main', bot_id: botId },
    intent: 'continue',
    onSaved: () => { savedCount += 1 },
  })
  await settle()
  app.device.ready = { principal: { network_id: networkId, device_id: deviceId, source: 'membership' }, entry: app.device.entry, info: { name: 'Mac' } }
  app.setSignGate(null)
  releaseSign()
  await assert.rejects(inFlight, /状态已变化/)
  assert.equal(savedCount, 0)
  assert.equal(app.outboxItems.size, 3)

  // localTabs.post must never self-deliver to SharedWorkspace listeners, while Offline commits notify Live listeners one-way.
  app.device.ready = null
  app.render()
  const received: unknown[] = []
  const stop = app.localTabs.listen((message) => { received.push(message) })
  try {
    app.localTabs.post({ type: 'outbox', networkId })
    assert.deepEqual(received, [], 'SharedWorkspace tabs.post must not self-deliver on mobile')

    let postPutSaved = 0
    app.setPutHook(() => {
      app.device.ready = { principal: { network_id: networkId, device_id: deviceId, source: 'membership' }, entry: app.device.entry, info: { name: 'Mac' } }
    })
    await app.render().actions.send(conversationId, '落盘瞬间重连', [], {
      target: { kind: 'bot_main', bot_id: botId },
      intent: 'continue',
      onSaved: () => { postPutSaved += 1 },
    })
    assert.equal(postPutSaved, 1, 'onSaved must still fire after a durable outbox commit')
    assert.equal(received.length, 1, 'Live listener receives the one-way outbox notification')
    assert.deepEqual({ ...(received[0] as Record<string, unknown>) }, { type: 'outbox', networkId })
  } finally {
    app.setPutHook(null)
    stop()
  }
})
