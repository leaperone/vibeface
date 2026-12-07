import type { KeyValue } from '../lib/platform.ts'
import { parseConversation, record } from './model.ts'
import type { ConversationPayload } from './types.ts'

type ConversationCacheScope = { networkId: string; deviceId: string }
type ConversationCacheKey = ConversationCacheScope & { conversationId: string }
export type CachedConversation = ConversationCacheKey & { savedAt: number; payload: ConversationPayload }
/**
 * The index of `[slot, revision, networkId, deviceId, conversationId, savedAt, bytes]` entries,
 * oldest first; each conversation is stored under this key, a dot and its slot. Keeping key and
 * size metadata in the index lets cold startup, `read(key)`, `stats`, `save`, and `clear` avoid
 * reading or deserializing untouched conversation slots.
 */
export const conversationCacheStorageKey = 'vibeface.conversation-cache'
export const conversationSlotKey = (slot: number) => `${conversationCacheStorageKey}.${slot}`
const conversationCacheLimits = { maxBytes: 12 * 1024 * 1024, maxConversations: 40 }
type IndexMeta = ConversationCacheKey & { slot: number; revision: number; savedAt: number; bytes: number }
type Stored = { record: CachedConversation; slot: number; revision: number; bytes: number }

/** The parser consumes local jobs, whereas the presentation payload also contains merged owner jobs. */
function parsePayload(value: unknown, conversationId: string): ConversationPayload {
  const payload = record(value)
  const scheduler = payload.scheduler == null ? null : record(payload.scheduler)
  return parseConversation({ ...payload, scheduler: scheduler && { ...scheduler, jobs: scheduler.local_jobs } }, conversationId)
}

function parseEntry(value: unknown): CachedConversation | null {
  try {
    const item = record(value)
    if (typeof item.networkId !== 'string' || !item.networkId || typeof item.deviceId !== 'string' || !item.deviceId || typeof item.conversationId !== 'string' || !item.conversationId
      || typeof item.savedAt !== 'number' || !Number.isSafeInteger(item.savedAt) || item.savedAt < 0) return null
    return { networkId: item.networkId, deviceId: item.deviceId, conversationId: item.conversationId, savedAt: item.savedAt, payload: parsePayload(item.payload, item.conversationId) }
  } catch { return null }
}

function parseIndex(raw: string | null): IndexMeta[] {
  if (raw === null) return []
  try {
    const value: unknown = JSON.parse(raw)
    if (!Array.isArray(value)) return []
    const parsed: IndexMeta[] = []
    for (const item of value) {
      if (!Array.isArray(item) || item.length !== 7) continue
      const [slot, revision, networkId, deviceId, conversationId, savedAt, size] = item as unknown[]
      if (typeof slot !== 'number' || !Number.isSafeInteger(slot) || slot < 0
        || typeof revision !== 'number' || !Number.isFinite(revision)
        || typeof networkId !== 'string' || !networkId
        || typeof deviceId !== 'string' || !deviceId
        || typeof conversationId !== 'string' || !conversationId
        || typeof savedAt !== 'number' || !Number.isSafeInteger(savedAt) || savedAt < 0
        || typeof size !== 'number' || !Number.isSafeInteger(size) || size <= 0) continue
      parsed.push({ slot, revision, networkId, deviceId, conversationId, savedAt, bytes: size })
    }
    return parsed
  } catch { return [] }
}

const sameScope = (item: ConversationCacheScope, scope: ConversationCacheScope) => item.networkId === scope.networkId && item.deviceId === scope.deviceId
const sameKey = (item: ConversationCacheKey, key: ConversationCacheKey) => sameScope(item, key) && item.conversationId === key.conversationId
function bytes(value: string): number {
  let total = 0
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code < 0x80) total += 1
    else if (code < 0x800) total += 2
    else if (code >= 0xd800 && code <= 0xdbff && i + 1 < value.length) {
      const next = value.charCodeAt(i + 1)
      if (next >= 0xdc00 && next <= 0xdfff) { total += 4; i += 1 }
      else total += 3
    } else total += 3
  }
  return total
}
// A slot never changes content under one revision, so cache instances over the same storage share what they parsed.
const parsedSlots = new WeakMap<KeyValue, Map<number, Stored>>()

/** Drops all in-memory parsed conversation snapshots cached for `storage` without modifying persisted data. */
export function clearConversationCacheMemory(storage: KeyValue): void {
  parsedSlots.get(storage)?.clear()
}

/** Display-only snapshots. No connection, write permission, outbox settlement or notification receipt is stored. */
export function createConversationCache(options: { storage: KeyValue; maxBytes?: number; maxConversations?: number; now?: () => number }) {
  const maxBytes = options.maxBytes ?? conversationCacheLimits.maxBytes
  const maxConversations = options.maxConversations ?? conversationCacheLimits.maxConversations
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 2 || !Number.isSafeInteger(maxConversations) || maxConversations < 1) throw new Error('本地会话缓存的容量不对。')
  const parsed = parsedSlots.get(options.storage) ?? new Map<number, Stored>()
  parsedSlots.set(options.storage, parsed)
  let previousRaw: string | null | undefined
  let metas: IndexMeta[] = []
  // Every slot the stored index names, even ones dropped on load, so a write never overwrites what the index still points to.
  let indexed: number[] = []
  const bound = (items: IndexMeta[]) => {
    const kept = items.filter((item) => item.bytes <= maxBytes).slice(-maxConversations)
    let total = kept.reduce((sum, item) => sum + item.bytes, 0)
    // Evict whole conversations: trimming arrays would falsely preserve their complete history coverage.
    while (total > maxBytes) total -= kept.shift()?.bytes ?? total
    return kept
  }
  const loadIndex = () => {
    let raw: string | null
    try { raw = options.storage.getItem(conversationCacheStorageKey) }
    catch { return metas }
    if (raw === previousRaw) return metas
    previousRaw = raw
    const index = parseIndex(raw)
    indexed = index.map((item) => item.slot)
    for (const slot of parsed.keys()) if (!indexed.includes(slot)) parsed.delete(slot)
    let next: IndexMeta[] = []
    for (const meta of index) {
      if (meta.bytes <= maxBytes) next = [...next.filter((entry) => !sameKey(entry, meta)), meta]
    }
    metas = bound(next.sort((left, right) => left.savedAt - right.savedAt))
    return metas
  }
  const readSlot = (meta: IndexMeta): Stored | null => {
    const cached = parsed.get(meta.slot)
    if (cached && cached.revision === meta.revision && sameKey(cached.record, meta)) return cached
    try {
      const value = options.storage.getItem(conversationSlotKey(meta.slot)) ?? ''
      const stored = value ? record(JSON.parse(value)) : null
      const entry = stored?.revision === meta.revision ? parseEntry(stored) : null
      if (!entry || !sameKey(entry, meta) || entry.savedAt !== meta.savedAt) return null
      const size = bytes(value)
      if (size > maxBytes) return null
      const item: Stored = { record: entry, slot: meta.slot, revision: meta.revision, bytes: size }
      parsed.set(meta.slot, item)
      return item
    } catch { return null }
  }
  const encodeIndex = (items: IndexMeta[]) => JSON.stringify(items.map((item) => [item.slot, item.revision, item.networkId, item.deviceId, item.conversationId, item.savedAt, item.bytes]))
  const persist = (items: IndexMeta[], written?: { item: Stored; raw: string }) => {
    const next = bound(items), raw = encodeIndex(next)
    // The active session can still switch between memory snapshots if disk storage becomes unavailable.
    metas = next
    if (written) {
      parsed.set(written.item.slot, written.item)
      options.storage.setItem(conversationSlotKey(written.item.slot), written.raw)
    }
    options.storage.setItem(conversationCacheStorageKey, raw)
    previousRaw = raw
    const kept = new Set(next.map((item) => item.slot))
    // Evicted, replaced and cleared conversations leave no readable copy behind.
    for (const slot of new Set([...indexed, ...items.map((item) => item.slot)])) {
      if (kept.has(slot)) continue
      options.storage.setItem(conversationSlotKey(slot), '')
      parsed.delete(slot)
    }
    indexed = [...kept]
  }
  const copy = (item: CachedConversation): CachedConversation => ({ ...item, payload: parsePayload(item.payload, item.conversationId) })
  return {
    read(key: ConversationCacheKey): CachedConversation | null {
      const meta = loadIndex().find((entry) => sameKey(entry, key))
      const item = meta ? readSlot(meta) : null
      return item ? copy(item.record) : null
    },
    /** Cached conversation IDs in `scope`, read from the lightweight index without decoding any slot. */
    keys(scope: ConversationCacheScope): string[] {
      return loadIndex().filter((item) => sameScope(item, scope)).map((item) => item.conversationId)
    },
    /** Shared snapshots: each stays the same object until its conversation is saved again, so callers must not modify them. */
    all(scope: ConversationCacheScope): CachedConversation[] {
      const items: CachedConversation[] = []
      for (const meta of loadIndex()) {
        if (!sameScope(meta, scope)) continue
        const stored = readSlot(meta)
        if (stored) items.push(stored.record)
      }
      return items
    },
    save(input: ConversationCacheKey & { payload: ConversationPayload }): void {
      const entry = parseEntry({ ...input, savedAt: (options.now ?? Date.now)() })
      if (!entry) throw new Error('不能缓存这段会话，记录格式不完整。')
      const previous = loadIndex(), revision = Math.random(), raw = JSON.stringify({ ...entry, revision }), size = bytes(raw)
      // An oversized conversation must not evict every other useful snapshot.
      if (size > maxBytes) return
      // A new slot keeps the indexed copy readable until the index names this one.
      const used = new Set([...indexed, ...previous.map((item) => item.slot)])
      let slot = 0
      while (used.has(slot)) slot += 1
      const meta: IndexMeta = { networkId: entry.networkId, deviceId: entry.deviceId, conversationId: entry.conversationId, savedAt: entry.savedAt, slot, revision, bytes: size }
      const item: Stored = { record: entry, slot, revision, bytes: size }
      persist([...previous.filter((saved) => !sameKey(saved, input)), meta], { item, raw })
    },
    clear(scope: ConversationCacheScope & { conversationId?: string }): void {
      persist(loadIndex().filter((item) => !sameScope(item, scope) || scope.conversationId !== undefined && item.conversationId !== scope.conversationId))
      // A crash between a slot write and the index leaves an unindexed slot; slots are reused lowest first, so they stay below this bound.
      const kept = new Set(indexed)
      for (let slot = 0; slot <= maxConversations + 1; slot += 1) {
        if (!kept.has(slot)) {
          parsed.delete(slot)
          if (options.storage.getItem(conversationSlotKey(slot))) options.storage.setItem(conversationSlotKey(slot), '')
        }
      }
    },
    reset(): void {
      parsed.clear()
      previousRaw = undefined
      metas = []
      indexed = []
    },
    stats(scope: ConversationCacheScope) {
      const items = loadIndex().filter((item) => sameScope(item, scope))
      return { conversations: items.length, bytes: items.reduce((sum, item) => sum + item.bytes, 0), maxBytes, maxConversations }
    },
  }
}
