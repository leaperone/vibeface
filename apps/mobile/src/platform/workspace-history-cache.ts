import type { Platform } from '@vibeface/client/lib/platform.ts'
import { parseWorkspaceHistory } from '@vibeface/client/workspace/model.ts'
import type { MessageSearchItem, WorkspaceHistory, WorkspaceHistoryItem } from '@vibeface/client/workspace/types.ts'

export type WorkspaceHistoryCacheScope = { networkId: string; deviceId: string; target: { kind: 'task' | 'channel'; id: string } }
type CachedWorkspaceHistory = WorkspaceHistoryCacheScope & {
  savedAt: number; title: string; botIds: string[]; events: WorkspaceHistoryItem[]; complete: boolean
}
type CachedWorkspaceSearchItem = Pick<MessageSearchItem, 'event_hash' | 'message_id' | 'conversation_id' | 'text' | 'created_at_ms' | 'speaker'>
type StoredHistory = WorkspaceHistoryCacheScope & { savedAt: number; title: string; botIds: string[]; pages: WorkspaceHistory[]; retainedAll: boolean }
const storageKey = 'workspace-history-cache'
function utf8Bytes(value: string): number {
  let count = 0
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i)
    if (code < 0x80) {
      count += 1
    } else if (code < 0x800) {
      count += 2
    } else if (code >= 0xd800 && code <= 0xdbff) {
      if (i + 1 < value.length) {
        const next = value.charCodeAt(i + 1)
        if (next >= 0xdc00 && next <= 0xdfff) {
          count += 4
          i += 1
          continue
        }
      }
      // Unpaired high surrogate encodes as U+FFFD (3 UTF-8 bytes) in TextEncoder.
      count += 3
    } else {
      count += 3
    }
  }
  return count
}
const scopeKey = (scope: WorkspaceHistoryCacheScope) => `${scope.networkId.length}:${scope.networkId}\0${scope.deviceId.length}:${scope.deviceId}\0${scope.target.kind}\0${scope.target.id}`
const validScope = (scope: WorkspaceHistoryCacheScope) => Boolean(scope.networkId && scope.deviceId && scope.target.id)

type CachedEntry = { key: string; record: StoredHistory; encoded: string; byteLen: number; display?: CachedWorkspaceHistory }

/** Cache records are read-only display data. Persisted cursors never authorize pagination after reconnect. */
export function createWorkspaceHistoryCache({ storage, now = Date.now, maxBytes = 8 * 1024 * 1024, maxScopes = 12, maxEvents = 2048 }: {
  storage: Platform['storage']; now?: () => number; maxBytes?: number; maxScopes?: number; maxEvents?: number
}) {
  if (!Number.isSafeInteger(maxBytes) || maxBytes < 2 || !Number.isSafeInteger(maxScopes) || maxScopes < 1 || !Number.isSafeInteger(maxEvents) || maxEvents < 1) throw new Error('本地历史缓存容量无效。')
  let previousRaw: string | null | undefined
  let previousEntries: CachedEntry[] = []
  let previousByScope = new Map<string, CachedEntry>()
  let statsCache = new Map<string, { conversations: number; bytes: number; maxBytes: number }>()
  function setCache(raw: string | null, entries: CachedEntry[]) {
    previousRaw = raw
    previousEntries = entries
    previousByScope = new Map()
    for (let i = 0; i < entries.length; i += 1) {
      const entry = entries[i]
      if (!previousByScope.has(entry.key)) previousByScope.set(entry.key, entry)
    }
    statsCache = new Map()
  }
  function parse(value: unknown): StoredHistory | null {
    if (!value || typeof value !== 'object' || !('networkId' in value) || typeof value.networkId !== 'string' || !('deviceId' in value) || typeof value.deviceId !== 'string' || !('target' in value) || !value.target || typeof value.target !== 'object' || !('kind' in value.target) || (value.target.kind !== 'task' && value.target.kind !== 'channel') || !('id' in value.target) || typeof value.target.id !== 'string') return null
    const scope: WorkspaceHistoryCacheScope = { networkId: value.networkId, deviceId: value.deviceId, target: { kind: value.target.kind, id: value.target.id } }
    if (!validScope(scope) || !('savedAt' in value) || typeof value.savedAt !== 'number' || !Number.isSafeInteger(value.savedAt) || value.savedAt < 0 || !('title' in value) || typeof value.title !== 'string' || !('botIds' in value) || !Array.isArray(value.botIds) || !('pages' in value) || !Array.isArray(value.pages) || !value.pages.length || !('retainedAll' in value) || typeof value.retainedAll !== 'boolean') return null
    const botIds: string[] = []
    for (const id of value.botIds) { if (typeof id !== 'string' || !id) return null; botIds.push(id) }
    const pages: WorkspaceHistory[] = value.pages.map(parseWorkspaceHistory)
    if (pages.some(page => page.coverage.scope !== scope.target.kind || page.history_authority !== pages[0].history_authority)) return null
    let totalEvents = 0
    const seen = new Set<string>()
    for (let p = 0; p < pages.length; p += 1) {
      const pageEvents = pages[p].events
      totalEvents += pageEvents.length
      if (totalEvents > maxEvents) return null
      for (let e = 0; e < pageEvents.length; e += 1) {
        const hash = pageEvents[e].event_hash
        if (seen.has(hash)) return null
        seen.add(hash)
      }
    }
    return { ...scope, savedAt: value.savedAt, title: value.title, botIds, pages, retainedAll: value.retainedAll }
  }
  function makeEntry(record: StoredHistory, preEncoded?: string, preBytes?: number): CachedEntry {
    const encoded = preEncoded ?? JSON.stringify(record)
    return { key: scopeKey(record), record, encoded, byteLen: preBytes ?? utf8Bytes(encoded) }
  }
  function allEntries(): CachedEntry[] {
    try {
      const raw = storage.getItem(storageKey)
      if (raw === previousRaw) return previousEntries
      if (!raw || utf8Bytes(raw) > maxBytes) { setCache(raw, []); return previousEntries }
      const values: unknown = JSON.parse(raw)
      if (!Array.isArray(values) || values.length > maxScopes) { setCache(raw, []); return previousEntries }
      const entries: CachedEntry[] = []
      for (let i = 0; i < values.length; i += 1) {
        try {
          const record = parse(values[i])
          if (record) entries.push(makeEntry(record))
        } catch { /* skip invalid entry */ }
      }
      setCache(raw, entries)
      return previousEntries
    } catch { setCache(null, []); return previousEntries }
  }
  function display(entry: CachedEntry): CachedWorkspaceHistory {
    if (entry.display !== undefined) return entry.display
    const { record } = entry
    const events = record.pages.length === 1 ? record.pages[0].events : record.pages.flatMap(page => page.events)
    const result: CachedWorkspaceHistory = {
      networkId: record.networkId,
      deviceId: record.deviceId,
      target: record.target,
      savedAt: record.savedAt,
      title: record.title,
      botIds: record.botIds,
      events,
      complete: record.retainedAll && record.pages.every(page => page.complete),
    }
    entry.display = result
    return result
  }
  function read(scope: WorkspaceHistoryCacheScope): CachedWorkspaceHistory | null {
    if (!validScope(scope)) return null
    allEntries()
    const entry = previousByScope.get(scopeKey(scope))
    if (!entry) return null
    return display(entry)
  }
  function encodeArray(entries: readonly CachedEntry[]): string {
    if (entries.length === 0) return '[]'
    const parts = new Array<string>(entries.length)
    for (let i = 0; i < entries.length; i += 1) parts[i] = entries[i].encoded
    return `[${parts.join(',')}]`
  }
  function write(scope: WorkspaceHistoryCacheScope, input: { history: WorkspaceHistory; title: string; botIds: string[] }) {
    if (!validScope(scope) || input.history.coverage.scope !== scope.target.kind) return false
    let events = input.history.events.slice(-maxEvents)
    let retainedAll = events.length === input.history.events.length
    const makeRecord = (): StoredHistory => {
      const pages: WorkspaceHistory[] = []
      for (let offset = 0; offset < events.length || !pages.length; offset += 512) pages.push(parseWorkspaceHistory({ ...input.history, events: events.slice(offset, offset + 512), coverage: { ...input.history.coverage, limit: 512 } }))
      return { ...scope, savedAt: now(), title: input.title, botIds: input.botIds, pages, retainedAll }
    }
    try {
      let record = makeRecord()
      let recordEncoded = JSON.stringify(record)
      let recordBytes = utf8Bytes(recordEncoded)
      while (recordBytes + 2 > maxBytes && events.length > 1) {
        events = events.slice(Math.max(1, Math.floor(events.length / 4)))
        retainedAll = false
        record = makeRecord()
        recordEncoded = JSON.stringify(record)
        recordBytes = utf8Bytes(recordEncoded)
      }
      if (recordBytes + 2 > maxBytes) return false
      const targetKey = scopeKey(scope)
      const entries = allEntries().filter(saved => saved.key !== targetKey).sort((a, b) => a.record.savedAt - b.record.savedAt)
      entries.push(makeEntry(record, recordEncoded, recordBytes))
      let totalBytes = 2 + (entries.length > 1 ? entries.length - 1 : 0)
      for (let i = 0; i < entries.length; i += 1) totalBytes += entries[i].byteLen
      while (entries.length > maxScopes || totalBytes > maxBytes) {
        const dropped = entries.shift()
        if (!dropped) break
        totalBytes -= dropped.byteLen + (entries.length > 0 ? 1 : 0)
      }
      const encoded = encodeArray(entries)
      storage.setItem(storageKey, encoded)
      const persisted = storage.getItem(storageKey) === encoded
      if (persisted) setCache(encoded, entries)
      return persisted
    } catch { return false }
  }
  return {
    read, write,
    clear(scope: Pick<WorkspaceHistoryCacheScope, 'networkId' | 'deviceId'>) {
      const entries = allEntries().filter(entry => entry.record.networkId !== scope.networkId || entry.record.deviceId !== scope.deviceId)
      const encoded = encodeArray(entries)
      storage.setItem(storageKey, encoded)
      if (storage.getItem(storageKey) !== encoded) throw new Error('本地历史缓存尚未清除，请重试。')
      previousRaw = undefined
      previousEntries = []
      previousByScope = new Map()
      statsCache = new Map()
    },
    reset() {
      previousRaw = undefined
      previousEntries = []
      previousByScope = new Map()
      statsCache = new Map()
    },
    stats(scope: Pick<WorkspaceHistoryCacheScope, 'networkId' | 'deviceId'>) {
      const entries = allEntries()
      const cacheKey = `${scope.networkId.length}:${scope.networkId}\0${scope.deviceId}`
      const cached = statsCache.get(cacheKey)
      if (cached !== undefined) return cached
      let conversations = 0
      let totalBytes = 2
      for (let i = 0; i < entries.length; i += 1) {
        const entry = entries[i]
        if (entry.record.networkId === scope.networkId && entry.record.deviceId === scope.deviceId) {
          if (conversations > 0) totalBytes += 1
          totalBytes += entry.byteLen
          conversations += 1
        }
      }
      const result = { conversations, bytes: totalBytes, maxBytes }
      statsCache.set(cacheKey, result)
      return result
    },
    all(scope: Pick<WorkspaceHistoryCacheScope, 'networkId' | 'deviceId'>): CachedWorkspaceHistory[] {
      if (!scope.networkId || !scope.deviceId) return []
      return allEntries().filter(entry => entry.record.networkId === scope.networkId && entry.record.deviceId === scope.deviceId).map(display)
    },
    search(scope: WorkspaceHistoryCacheScope, query: string): CachedWorkspaceSearchItem[] {
      const needle = query.trim().toLocaleLowerCase()
      if (!needle) return []
      return read(scope)?.events.flatMap(event => {
        const body = event.body
        const message = body.type === 'input_posted' || body.type === 'message_posted' ? body : body.type === 'workspace_commanded' && body.command.kind === 'post_channel_message' ? body.command : null
        if (!message || !message.text.toLocaleLowerCase().includes(needle)) return []
        return [{ event_hash: event.event_hash, message_id: message.message_id, conversation_id: event.scope_id, text: message.text, created_at_ms: event.created_at_ms, speaker: event.speaker }]
      }) ?? []
    },
  }
}
