import type { BotMessage, BotMessageRole } from '@vibeface/client/bots.ts'
import type { KeyValue } from '@vibeface/client/lib/platform.ts'

export type PinScope = {
  networkId?: string | null
  deviceId?: string | null
  botId?: string | null
}

export type PinnedMessageRecord = {
  key: string
  messageId: string
  role: BotMessageRole
  phoneCallRef?: string
  createdAtMs: number
}

export function isEphemeralMessageId(id: string) {
  return id.startsWith('sending-')
}

export function pinScopeKey({ networkId, deviceId, botId }: PinScope) {
  if (!networkId || !deviceId || !botId) return null
  return 'bot-pins:' + JSON.stringify([networkId, deviceId, botId])
}

// The Node assigns a different turn ID when it imports a phone exchange.
function phoneRef(message: BotMessage, messages: readonly BotMessage[]) {
  if (message.role === 'user') return message.call_ref?.startsWith('phone-') ? message.call_ref : undefined
  if (message.role !== 'assistant' || !message.message_id.startsWith('reply-')) return
  const userId = message.message_id.slice('reply-'.length)
  if (userId.startsWith('phone-')) return userId
  const ref = messages.find(m => m.role === 'user' && m.message_id === userId)?.call_ref
  return ref?.startsWith('phone-') ? ref : undefined
}

function recordKey(id: string, role: BotMessageRole, ref?: string) {
  return ref ? `phone:${ref}:${role}` : 'msg:' + id
}

export function createPinRecord(message: BotMessage, messages: readonly BotMessage[] = []): PinnedMessageRecord | null {
  const { message_id: messageId, role, created_at_ms: createdAtMs } = message
  if (isEphemeralMessageId(messageId)) return null
  const phoneCallRef = phoneRef(message, messages)
  return { key: recordKey(messageId, role, phoneCallRef), messageId, role, phoneCallRef, createdAtMs }
}

export function resolvePinnedMessage(pin: PinnedMessageRecord, messages: readonly BotMessage[]) {
  const direct = messages.find(m => m.message_id === pin.messageId && m.role === pin.role)
  if (direct || !pin.phoneCallRef) return direct ?? null
  const user = messages.find(m => m.role === 'user' && m.call_ref === pin.phoneCallRef)
  if (!user || pin.role === 'user') return user ?? null
  return messages.find(m => m.role === 'assistant' && m.message_id === 'reply-' + user.message_id) ?? null
}

export function decodePins(raw: string | null): PinnedMessageRecord[] {
  if (!raw) return []
  try {
    const data: unknown = JSON.parse(raw)
    if (!Array.isArray(data)) return []
    const pins = new Map<string, PinnedMessageRecord>()
    for (const item of data) {
      if (!item || typeof item !== 'object') continue
      const { messageId, role, phoneCallRef, createdAtMs } = item
      if (typeof messageId !== 'string' || !messageId || isEphemeralMessageId(messageId) ||
        !['user', 'assistant', 'error'].includes(role) || !Number.isFinite(createdAtMs) ||
        (phoneCallRef !== undefined && (typeof phoneCallRef !== 'string' || !phoneCallRef.startsWith('phone-')))) continue
      const key = recordKey(messageId, role, phoneCallRef)
      if (!pins.has(key)) pins.set(key, { key, messageId, role, createdAtMs, ...(phoneCallRef && { phoneCallRef }) })
    }
    return [...pins.values()]
  } catch {
    return []
  }
}

export function createPinStore(storage: KeyValue) {
  function read(scope: PinScope) {
    const key = pinScopeKey(scope)
    if (!key) return null
    try { return decodePins(storage.getItem(key)) } catch { return null }
  }

  function save(scope: PinScope, pins: readonly PinnedMessageRecord[]) {
    const key = pinScopeKey(scope)
    if (!key) return false
    try {
      storage.setItem(key, JSON.stringify(pins.map(({ messageId, role, createdAtMs, phoneCallRef }) =>
        ({ messageId, role, createdAtMs, phoneCallRef }))))
      return true
    } catch { return false }
  }

  function remove(scope: PinScope, key: string) {
    const current = read(scope)
    const pins = (current ?? []).filter(pin => pin.key !== key)
    return { pins, persisted: !!current && save(scope, pins) }
  }

  function toggle(scope: PinScope, message: BotMessage, messages: readonly BotMessage[] = []) {
    const current = read(scope)
    const record = createPinRecord(message, messages)
    if (!record || !current) return { pins: current ?? [], pinned: false, persisted: false }
    const existing = current.find(p => p.key === record.key || p.messageId === record.messageId)
    const pins = existing ? current.filter(p => p !== existing) : [record, ...current]
    return { pins, pinned: !existing, persisted: save(scope, pins) }
  }

  return { load: (scope: PinScope) => read(scope) ?? [], save, toggle, remove }
}

type LocateResult =
  | { status: 'found'; messageId: string; pagesLoaded: number }
  | { status: 'aborted' | 'offline' }
  | { status: 'error'; message: string }
  | { status: 'not_found'; reason: 'exhausted' | 'no_progress' }

export async function locatePinnedMessage(deps: {
  pin: PinnedMessageRecord
  readLiveState(): {
    messages: readonly BotMessage[]
    nextBefore: string | null
    connected: boolean
    loadingOlder: boolean
    olderError: string | null
  }
  loadOlderMessages(): Promise<void>
  isAborted(): boolean
  waitForOlderIdle?(): Promise<void>
}): Promise<LocateResult> {
  const seen = new Set<string>()
  while (!deps.isAborted()) {
    const live = deps.readLiveState()
    const match = resolvePinnedMessage(deps.pin, live.messages)
    if (match) return { status: 'found', messageId: match.message_id, pagesLoaded: seen.size }
    if (!live.connected) return { status: 'offline' }
    if (seen.size && live.olderError) return { status: 'error', message: live.olderError }
    if (live.loadingOlder && deps.waitForOlderIdle) {
      await deps.waitForOlderIdle()
      continue
    }
    if (!live.nextBefore) return { status: 'not_found', reason: 'exhausted' }
    if (seen.has(live.nextBefore)) return { status: 'not_found', reason: 'no_progress' }
    seen.add(live.nextBefore)
    await deps.loadOlderMessages()
  }
  return { status: 'aborted' }
}

function truncate(text: string, length: number) {
  if (text.length <= length) return text
  const chars = Array.from(text)
  return chars.length <= length ? text : chars.slice(0, length - 1).join('').trimEnd() + '…'
}

export function previewText(content: string, maxLength = 80) {
  return truncate(content.replace(/\s+/g, ' ').trim(), maxLength)
}

export function formatQuoteForDraft(existing: string, content: string, author?: string) {
  const lines = content.split(/\r?\n/).map(line => line.trim()).filter(Boolean)
  if (!lines.length) return existing
  const snippet = truncate(lines.slice(0, 4).join('\n') + (lines.length > 4 ? '…' : ''), 240)
  const prefix = author ? '> ' + author.replace(/\s+/g, ' ') + '：\n' : ''
  const block = prefix + snippet.split('\n').map(line => '> ' + line).join('\n') + '\n\n'
  return existing.trimStart().startsWith('> ') ? existing + '\n\n' + block : block + existing
}
