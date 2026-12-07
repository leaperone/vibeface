import type { KeyValue } from '@vibeface/client/lib/platform.ts'

type ReadingPosition = { kind: 'latest' } | { kind: 'message'; messageId: string }
type SavedPosition = { conversationId: string; position: ReadingPosition }

function position(value: unknown): ReadingPosition | null {
  if (!value || typeof value !== 'object' || !('kind' in value)) return null
  if (value.kind === 'latest') return { kind: 'latest' }
  if (value.kind === 'message' && 'messageId' in value && typeof value.messageId === 'string' && value.messageId.length > 0 && value.messageId.length <= 512) return { kind: 'message', messageId: value.messageId }
  return null
}

function samePosition(a: ReadingPosition, b: ReadingPosition): boolean {
  if (a.kind !== b.kind) return false
  return a.kind === 'latest' || (b.kind === 'message' && a.messageId === b.messageId)
}

export function readingPositions(storage: KeyValue, identity: { networkId: string; deviceId: string }) {
  const key = `vibeface.reading-positions.${JSON.stringify([identity.networkId, identity.deviceId])}`
  let cachedRaw: string | null | undefined
  let cachedRecords: SavedPosition[] = []
  let cachedById = new Map<string, ReadingPosition>()
  const setCache = (raw: string | null, records: SavedPosition[]) => {
    cachedRaw = raw
    cachedRecords = records
    cachedById = new Map()
    for (let i = 0; i < records.length; i += 1) {
      cachedById.set(records[i].conversationId, records[i].position)
    }
  }
  const read = (): SavedPosition[] => {
    try {
      const raw = storage.getItem(key)
      if (raw === cachedRaw) return cachedRecords
      if (!raw || raw.length > 128 * 1024) { setCache(raw, []); return cachedRecords }
      const value: unknown = JSON.parse(raw)
      if (!Array.isArray(value)) { setCache(raw, []); return cachedRecords }
      const parsedRecords: SavedPosition[] = []
      for (let i = 0; i < value.length; i += 1) {
        const item: unknown = value[i]
        if (!item || typeof item !== 'object' || !('conversationId' in item) || !('position' in item) || typeof item.conversationId !== 'string') continue
        const parsed = position(item.position)
        if (parsed && item.conversationId.length <= 512) parsedRecords.push({ conversationId: item.conversationId, position: parsed })
      }
      const bounded = parsedRecords.length > 64 ? parsedRecords.slice(-64) : parsedRecords
      setCache(raw, bounded)
      return cachedRecords
    } catch { setCache(null, []); return cachedRecords }
  }
  return {
    get(conversationId: string): ReadingPosition | null {
      read()
      return cachedById.get(conversationId) ?? null
    },
    save(conversationId: string, value: ReadingPosition) {
      if (!identity.networkId || !identity.deviceId || !conversationId || conversationId.length > 512) return
      const normalized = position(value)
      if (!normalized) return
      const current = read()
      const tail = current.length > 0 ? current[current.length - 1] : undefined
      if (tail && tail.conversationId === conversationId && samePosition(tail.position, normalized)) return
      const next: SavedPosition[] = []
      for (let i = 0; i < current.length; i += 1) {
        if (current[i].conversationId !== conversationId) next.push(current[i])
      }
      next.push({ conversationId, position: normalized })
      const bounded = next.length > 64 ? next.slice(-64) : next
      const encoded = JSON.stringify(bounded)
      try {
        storage.setItem(key, encoded)
        setCache(encoded, bounded)
      } catch { /* Reading remains available when optional local persistence fails. */ }
    },
    clear() {
      storage.setItem(key, '[]')
      setCache('[]', [])
    },
  }
}
