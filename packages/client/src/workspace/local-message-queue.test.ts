import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import test from 'node:test'
import { OutboxCorruptError, type OutboxItem } from '../lib/outbox.ts'
import { decodeOutbox, verifyOutbox } from './outbox-codec.ts'
import { inputSequences, messageLane, nextInputSequence, queueLocalMainMessage } from './local-message-queue.ts'
import { networkKey } from './storage.ts'

const networkId = 'a'.repeat(64)
const clientId = 'b'.repeat(64)
const conversationId = 'chat-1'
const botId = 'bot-1'

function makeHarness() {
  const storage = new Map<string, string>()
  const outboxItems = new Map<string, OutboxItem>()
  const signedPayloads: (string | Uint8Array)[] = []
  let corruptCalls = 0
  const encoder = new TextEncoder()
  const sign = (payload: string | Uint8Array) => createHash('sha256').update(payload).digest('hex').repeat(2)
  const platform = {
    storage: {
      getItem: (key: string) => storage.get(key) ?? null,
      setItem: (key: string, value: string) => { storage.set(key, value) },
    },
    outbox: {
      all: async () => [...outboxItems.values()],
      put: async (item: OutboxItem) => { outboxItems.set(item.key, item) },
      delete: async (key: string) => { outboxItems.delete(key) },
      corrupt: (): never => { corruptCalls += 1; throw new OutboxCorruptError() },
    },
    secure: {
      attestationPayload: (net: string, scope: string, body: string) => encoder.encode(`attestation|${net}|${scope}|${body}`),
      verify: (_deviceId: string, _purpose: string, payload: Uint8Array, signature: string) => {
        if (signature !== sign(payload)) throw new Error('bad signature')
      },
    },
    transport: {
      signClient: async (_purpose: string, payload: string | Uint8Array) => {
        signedPayloads.push(payload)
        return sign(payload)
      },
    },
  }
  return { platform, storage, outboxItems, signedPayloads, corruptCalls: () => corruptCalls }
}

test('nextInputSequence increments, rejects a corrupt lane, and reports overflow', () => {
  assert.equal(nextInputSequence({}, 'lane'), 1)
  assert.equal(nextInputSequence({ lane: 3 }, 'lane'), 4)
  assert.equal(nextInputSequence({ lane: Number.MAX_SAFE_INTEGER }, 'lane'), null)
  assert.throws(() => nextInputSequence({ lane: -1 }, 'lane'), /本地输入顺序损坏/)
})

test('queueLocalMainMessage signs, increments sequence, and writes verifiable saved outbox entries', async () => {
  const harness = makeHarness()
  const first = await queueLocalMainMessage({
    platform: harness.platform,
    networkId,
    clientId,
    conversationId,
    botId,
    text: '离线第一条消息',
  })
  const second = await queueLocalMainMessage({
    platform: harness.platform,
    networkId,
    clientId,
    conversationId,
    botId,
    text: '离线第二条消息',
    quotes: first.message_id,
  })
  assert.equal(first.sequence, 1)
  assert.equal(second.sequence, 2)
  assert.equal(first.delivery, 'saved')
  assert.equal(second.delivery, 'saved')
  assert.equal(second.quotes, first.message_id)
  assert.equal(harness.outboxItems.size, 2)

  const decoded = [...harness.outboxItems.values()].map(item => decodeOutbox(item, item.key))
  await verifyOutbox(decoded, harness.platform.secure)

  const sequenceKey = `vibeface.${networkKey(`input-sequences.${clientId}`, networkId)}`
  const savedSequences = inputSequences(JSON.parse(harness.storage.get(sequenceKey) ?? '{}'))
  assert.equal(savedSequences[messageLane({ conversation_id: conversationId, target: { kind: 'bot_main', bot_id: botId } })], 2)
})

test('queueLocalMainMessage runs beforeQueue before the durable outbox write', async () => {
  const harness = makeHarness()
  let observed = false
  await queueLocalMainMessage({
    platform: harness.platform,
    networkId,
    clientId,
    conversationId,
    botId,
    text: '审批先处理',
    beforeQueue: async () => {
      observed = harness.outboxItems.size === 0
    },
  })
  assert.equal(observed, true)
  assert.equal(harness.outboxItems.size, 1)
})

test('queueLocalMainMessage refuses writes and skips signing when outbox or input-sequences is corrupt', async () => {
  const harness = makeHarness()
  const badKey = `${networkId}.${clientId}:message:corrupt-1`
  harness.outboxItems.set(badKey, { key: badKey, method: 'message', scope_id: conversationId, created_at_ms: 1, delivery: 'saved', params: {} } as unknown as OutboxItem)
  const snapshot = JSON.stringify([...harness.outboxItems])

  await assert.rejects(
    queueLocalMainMessage({ platform: harness.platform, networkId, clientId, conversationId, botId, text: '不应写入' }),
    OutboxCorruptError,
  )
  assert.equal(harness.signedPayloads.length, 0)
  assert.equal(JSON.stringify([...harness.outboxItems]), snapshot)
  assert.equal(harness.corruptCalls(), 1)

  harness.outboxItems.clear()
  const sequenceKey = `vibeface.${networkKey(`input-sequences.${clientId}`, networkId)}`
  harness.storage.set(sequenceKey, JSON.stringify({ bad: -1 }))
  await assert.rejects(
    queueLocalMainMessage({ platform: harness.platform, networkId, clientId, conversationId, botId, text: '序列损坏' }),
    OutboxCorruptError,
  )
  assert.equal(harness.signedPayloads.length, 0)
  assert.equal(harness.outboxItems.size, 0)
})

test('queueLocalMainMessage rejects a bot_id mapped to a conflicting conversation_id in outbox', async () => {
  const harness = makeHarness()
  await queueLocalMainMessage({
    platform: harness.platform,
    networkId,
    clientId,
    conversationId: 'chat-1',
    botId,
    text: '绑定原会话',
  })
  const before = harness.outboxItems.size
  await assert.rejects(
    queueLocalMainMessage({
      platform: harness.platform,
      networkId,
      clientId,
      conversationId: 'chat-other',
      botId,
      text: '冲突会话',
    }),
    OutboxCorruptError,
  )
  assert.equal(harness.outboxItems.size, before)
})

test('queueLocalMainMessage does not fail after durable put when UI guard transitions mid-commit', async () => {
  const harness = makeHarness()
  let transitioned = false
  const originalPut = harness.platform.outbox.put
  harness.platform.outbox.put = async (item) => {
    await originalPut(item)
    transitioned = true
  }
  const saved = await queueLocalMainMessage({
    platform: harness.platform,
    networkId,
    clientId,
    conversationId,
    botId,
    text: '落盘后切换连接',
    guard: () => { if (transitioned) throw new Error('设备状态已变化，输入仍留在编辑器。') },
  })
  assert.equal(saved.delivery, 'saved')
  assert.equal(saved.text, '落盘后切换连接')
  assert.equal(harness.outboxItems.size, 1)
})
