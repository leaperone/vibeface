import { inputTargetKey, prepareSend } from '../chat/protocol.ts'
import { record } from '../lib/node.ts'
import { enqueue, OutboxCorruptError, type OutboxStore } from '../lib/outbox.ts'
import type { Platform } from '../lib/platform.ts'
import { parsePendingMessage } from './model.ts'
import { decodeOutbox, verifyOutbox } from './outbox-codec.ts'
import { networkKey, storageOf } from './storage.ts'
import type { InputOptions, InputTarget, PendingMessage } from './types.ts'
import { writeBody, writeKeySuffix } from './write-request.ts'

export function inputSequences(value: unknown): Record<string, number> {
  const data = record(value), result: Record<string, number> = Object.create(null)
  for (const [key, item] of Object.entries(data)) {
    if (typeof item !== 'number' || !Number.isSafeInteger(item) || item < 0) throw new OutboxCorruptError()
    result[key] = item
  }
  return result
}

/** Next monotonic sequence for `lane`, or `null` when the stored value would overflow. */
export function nextInputSequence(sequences: Record<string, number>, lane: string): number | null {
  const prior = sequences[lane]
  if (prior !== undefined && (typeof prior !== 'number' || !Number.isSafeInteger(prior) || prior < 0)) {
    throw new Error('本地输入顺序损坏，已暂停发送。')
  }
  if ((prior ?? 0) === Number.MAX_SAFE_INTEGER) return null
  return (prior ?? 0) + 1
}

export function messageLane(message: Pick<PendingMessage, 'target' | 'conversation_id'>): string {
  const { target } = message
  const scope = target.kind === 'task' || target.kind === 'channel_task'
    ? JSON.stringify(['workspace_task', target.task_id])
    : inputTargetKey(target)
  return `${message.conversation_id}:${scope}`
}

export type LocalQueuePlatform = Pick<Platform, 'storage' | 'outbox' | 'inputLock'> & {
  secure: Pick<Platform['secure'], 'attestationPayload' | 'verify'>
  transport: Pick<Platform['transport'], 'signClient'>
}

export type QueueLocalMainMessageInput = {
  platform: LocalQueuePlatform
  networkId: string
  clientId: string
  conversationId: string
  botId: string
  text: string
  quotes?: string
  guard?: () => void
  onCorrupt?: () => never
  onPrepared?: InputOptions['onPrepared']
  beforeQueue?: () => Promise<void>
}

/**
 * Signs and durably enqueues a plain `bot_main` text message (`intent: 'continue'`, no attachments)
 * into the device's local outbox without requiring an online or aligned Node session.
 */
export async function queueLocalMainMessage(input: QueueLocalMainMessageInput): Promise<PendingMessage> {
  const { platform, networkId, clientId, conversationId, botId, text, quotes, guard, onCorrupt, onPrepared, beforeQueue } = input
  const prefix = `${networkId}.${clientId}:`
  const target: InputTarget = { kind: 'bot_main', bot_id: botId }
  const lane = messageLane({ target, conversation_id: conversationId })
  const inputLock: NonNullable<Platform['inputLock']> = platform.inputLock ?? ((_name, save) => save())
  const { readStorage, writeStorage } = storageOf(platform.storage)
  const lease = platform.outbox.lease?.()
  const checkLedger = () => {
    lease?.()
    platform.outbox.guard?.()
  }
  const checkReady = () => {
    guard?.()
    checkLedger()
  }
  const failCorrupt = (): never => {
    if (onCorrupt) return onCorrupt()
    if (platform.outbox.corrupt) return platform.outbox.corrupt()
    throw new OutboxCorruptError()
  }
  const scopedOutbox: OutboxStore = {
    guard: checkLedger,
    lease: () => checkLedger,
    all: async () => {
      checkLedger()
      try {
        const items = (await platform.outbox.all()).map(item => decodeOutbox(item, item.key))
        await verifyOutbox(items, platform.secure)
        checkLedger()
        const scopedItems = items.filter(item => item.key.startsWith(prefix))
        for (const item of scopedItems) {
          if (item.method !== 'message') continue
          const itemTarget = item.params.target
          const command = item.prerequisite?.params.command
          const ownerId = command?.kind === 'create_task' ? command.owner_bot : 'bot_id' in itemTarget ? itemTarget.bot_id : undefined
          if (ownerId === botId && item.scope_id !== conversationId) failCorrupt()
        }
        return scopedItems
      } catch (cause) {
        if (cause instanceof OutboxCorruptError) failCorrupt()
        throw cause
      }
    },
    put: async item => {
      checkReady()
      if (!item.key.startsWith(prefix)) failCorrupt()
      await platform.outbox.put(item)
      // Once durably committed, check only ledger integrity so a UI transition never misreports a saved message as unsaved.
      checkLedger()
    },
    delete: async key => {
      checkLedger()
      if (!key.startsWith(prefix)) failCorrupt()
      await platform.outbox.delete(key)
      checkLedger()
    },
  }

  return inputLock(`${prefix}input-save:${lane}`, async () => {
    checkReady()
    await scopedOutbox.all()
    checkReady()
    const sequenceKey = networkKey(`input-sequences.${clientId}`, networkId)
    const prepared = await inputLock(sequenceKey, async () => {
      checkReady()
      let sequences: Record<string, number>
      try { sequences = inputSequences(readStorage(sequenceKey, {}, true)) } catch { return failCorrupt() }
      const sequence = nextInputSequence(sequences, lane)
      if (sequence === null) return failCorrupt()
      const next = prepareSend({ conversationId, text, target, sequence, intent: 'continue', reportResults: true, files: false, quotes })
      if (!next.ok) throw new Error(next.error)
      writeStorage(sequenceKey, { ...sequences, [lane]: sequence }, true)
      return next
    })
    const payload = platform.secure.attestationPayload(networkId, conversationId, JSON.stringify(writeBody({ method: 'message', params: prepared.body }, clientId)))
    const signature = await platform.transport.signClient('attestation', payload)
    checkReady()
    const attestation = { device_id: clientId, signature }
    onPrepared?.({ message_id: prepared.body.message_id, conversation_id: conversationId, target })
    await beforeQueue?.()
    const queued = await enqueue(scopedOutbox, {
      key: prefix + writeKeySuffix({ method: 'message', params: prepared.body }),
      method: 'message',
      scope_id: conversationId,
      params: { ...prepared.body, attestation },
      created_at_ms: prepared.pending.created_at_ms,
      uploads: [],
      delivery: 'saved',
    })
    return parsePendingMessage(queued)
  })
}
