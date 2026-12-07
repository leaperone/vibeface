import type { KeyValue, NotificationDestination } from '@vibeface/client/lib/platform.ts'

type Opening = { key: string; destination: NotificationDestination; receivedAt: number }
const storageKey = 'notification-openings'
export const DEFAULT_MAX_PENDING_OPENINGS = 100
export const DEFAULT_PENDING_OPENING_TTL_MS = 7 * 24 * 60 * 60 * 1000

function destination(value: unknown): NotificationDestination | null {
  if (!value || typeof value !== 'object' || !('network_id' in value) || !('device_id' in value) || !('notification_id' in value) || !('conversation_id' in value)) return null
  const { network_id, device_id, notification_id, conversation_id } = value
  if (typeof network_id !== 'string' || typeof device_id !== 'string' || typeof notification_id !== 'string' || typeof conversation_id !== 'string') return null
  if (![network_id, device_id, notification_id, conversation_id].every(value => value.length > 0 && value.length <= 256)) return null
  return { network_id, device_id, notification_id, conversation_id }
}

/** Cold launches and listener replays feed the same durable queue. Only the current workspace can consume it. */
export function notificationOpenings(storage: KeyValue, options: {
  maxPending?: number
  pendingTtlMs?: number
  now?: () => number
} = {}) {
  const maxPending = options.maxPending ?? DEFAULT_MAX_PENDING_OPENINGS
  const pendingTtlMs = options.pendingTtlMs ?? DEFAULT_PENDING_OPENING_TTL_MS
  const now = options.now ?? Date.now
  let listener: ((target: NotificationDestination) => Promise<boolean>) | null = null
  let epoch = 0
  let running = false
  let again = false
  let pending: Opening[] = []
  let completed: string[] = []
  const prunePending = (items: Opening[]) => {
    const cutoff = now() - pendingTtlMs
    return items.filter(item => item.receivedAt >= cutoff).slice(-maxPending)
  }
  const persist = () => storage.setItem(storageKey, JSON.stringify({ pending, completed }))
  try {
    const saved: unknown = JSON.parse(storage.getItem(storageKey) ?? '{}')
    if (saved && typeof saved === 'object' && 'completed' in saved && Array.isArray(saved.completed)) {
      completed = saved.completed.filter((key): key is string => typeof key === 'string').slice(-1000)
    }
    if (saved && typeof saved === 'object' && 'pending' in saved && Array.isArray(saved.pending)) {
      const loaded: Opening[] = []
      let mutated = false
      for (const item of saved.pending) {
        if (!item || typeof item !== 'object' || !('key' in item) || typeof item.key !== 'string' || !('destination' in item)) continue
        const target = destination(item.destination)
        if (!target) continue
        let receivedAt: number
        if (!('receivedAt' in item) || item.receivedAt === undefined) {
          receivedAt = now()
          mutated = true
        } else if (typeof item.receivedAt === 'number' && Number.isFinite(item.receivedAt)) {
          receivedAt = item.receivedAt
        } else continue
        loaded.push({ key: item.key, destination: target, receivedAt })
      }
      pending = prunePending(loaded)
      if (mutated || pending.length !== loaded.length) persist()
    }
  } catch { /* Malformed local state cannot supply a navigation target. */ }
  async function flush() {
    if (running) { again = true; return }
    running = true
    const version = epoch
    try {
      const beforePrune = pending.length
      pending = prunePending(pending)
      if (pending.length !== beforePrune) persist()
      for (const item of [...pending]) {
        const consumer = listener
        if (!consumer) break
        let consumed = false
        try { consumed = await consumer(item.destination) } catch {}
        if (version !== epoch) break
        if (!consumed) continue
        pending = pending.filter(candidate => candidate.key !== item.key)
        completed = [...completed, item.key].slice(-1000)
        persist()
      }
    } finally {
      running = false
      if (again) { again = false; void flush() }
    }
  }
  return {
    receive(key: string, data: unknown) {
      const target = destination(data)
      if (!target) return
      const beforePrune = pending.length
      pending = prunePending(pending)
      if (completed.includes(key) || pending.some(item => item.key === key)) {
        if (pending.length !== beforePrune) persist()
        return
      }
      pending = prunePending([...pending, { key, destination: target, receivedAt: now() }])
      persist()
      void flush()
    },
    watch(consumer: (target: NotificationDestination) => Promise<boolean>) {
      listener = consumer
      void flush()
      return () => { if (listener === consumer) listener = null }
    },
    flush,
    clear() { epoch++; listener = null; pending = []; completed = []; persist() },
  }
}
