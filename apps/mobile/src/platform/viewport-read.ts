import { unreadReply } from '@vibeface/client/chat/timeline.ts'
import type { NotificationRecord, WorkspaceHistoryItem } from '@vibeface/client/workspace/types.ts'

export type MessageRowLayout = { y: number; height: number }
type MessageViewport = { top: number; height: number }

/** Require half of the row, or half of the viewport for a message taller than the screen. */
export function visibleWorkspaceNotifications(input: {
  events: readonly WorkspaceHistoryItem[]
  rows: ReadonlyMap<string, MessageRowLayout>
  viewport: MessageViewport
  notifications: readonly NotificationRecord[]
}): NotificationRecord[] {
  const { top, height } = input.viewport
  if (!Number.isFinite(top) || !Number.isFinite(height) || height <= 0 || input.notifications.length === 0 || input.events.length === 0 || input.rows.size === 0) return []
  const candidates: NotificationRecord[] = []
  const wantedIds = new Set<string>()
  const bottom = top + height
  for (let i = 0; i < input.notifications.length; i += 1) {
    const notification = input.notifications[i]
    if (!unreadReply(notification)) continue
    const row = input.rows.get(notification.notification_id)
    if (!row || !Number.isFinite(row.y) || !Number.isFinite(row.height) || row.height <= 0) continue
    const overlap = Math.min(bottom, row.y + row.height) - Math.max(top, row.y)
    if (overlap >= Math.min(row.height, height) / 2) {
      candidates.push(notification)
      wantedIds.add(notification.notification_id)
    }
  }
  if (candidates.length === 0) return []
  const proven = new Set<string>()
  for (let i = 0; i < input.events.length; i += 1) {
    const event = input.events[i]
    if (!wantedIds.has(event.event_hash)) continue
    const body = event.body
    if (body.type !== 'input_posted' && body.type !== 'message_posted' && !(body.type === 'workspace_commanded' && body.command.kind === 'post_channel_message')) continue
    proven.add(event.event_hash)
    if (proven.size === wantedIds.size) break
  }
  if (proven.size === 0) return []
  if (proven.size === wantedIds.size) return candidates
  return candidates.filter(notification => proven.has(notification.notification_id))
}

type Observation = {
  scope: string
  notifications: readonly NotificationRecord[]
  current(): boolean
  acknowledge(notification: NotificationRecord): Promise<void>
}
type StoredObservation = Observation & {
  keys: string[]
  keySet: Set<string>
}
type Fingerprint = { kind: NotificationRecord['kind']; text: NotificationRecord['text']; target: NotificationRecord['target'] }
const identity = (scope: string, notification: NotificationRecord) => `${scope.length}:${scope}\0${notification.conversation_id.length}:${notification.conversation_id}\0${notification.notification_id}`
function sameTarget(a: NotificationRecord['target'], b: NotificationRecord['target']): boolean {
  if (a === b) return true
  if (!a || !b || a.kind !== b.kind) return false
  if (a.kind === 'bot_main' && b.kind === 'bot_main') return a.bot_id === b.bot_id
  if (a.kind === 'task' && b.kind === 'task') return a.task_id === b.task_id
  if (a.kind === 'channel_member' && b.kind === 'channel_member') return a.channel_id === b.channel_id && a.bot_id === b.bot_id
  if (a.kind === 'channel_task' && b.kind === 'channel_task') return a.channel_id === b.channel_id && a.task_id === b.task_id
  if (a.kind === 'work' && b.kind === 'work') return a.work_id === b.work_id
  if (a.kind === 'routine' && b.kind === 'routine') return a.trigger === b.trigger
  return JSON.stringify(a) === JSON.stringify(b)
}
function sameFingerprint(a: Fingerprint | undefined, b: NotificationRecord): boolean {
  return a !== undefined && a.kind === b.kind && a.text === b.text && sameTarget(a.target, b.target)
}

/** Dwell and signed-ack ownership live outside scroll callbacks; callbacks only update the observation. */
export function createViewportRead(options: {
  dwellMs?: number
  maxFinished?: number
  now?: () => number
  schedule?: (work: () => void, delay: number) => () => void
} = {}) {
  const dwell = options.dwellMs ?? 600, maxFinished = options.maxFinished ?? 512, now = options.now ?? Date.now
  const schedule = options.schedule ?? ((work, delay) => { const timer = setTimeout(work, delay); return () => clearTimeout(timer) })
  let observation: StoredObservation | null = null, version = 0, running = false
  let cancelTimer: (() => void) | null = null, deadline: number | null = null
  const since = new Map<string, number>(), fingerprints = new Map<string, Fingerprint>()
  const attempted = new Set<string>(), finished = new Set<string>(), inFlight = new Set<string>()
  function cancel() { cancelTimer?.(); cancelTimer = null; deadline = null }
  function recordFinished(key: string) {
    finished.delete(key)
    if (finished.size >= maxFinished) {
      const oldest = finished.values().next().value
      if (oldest !== undefined) finished.delete(oldest)
    }
    finished.add(key)
  }
  function invalidate() {
    version++; observation = null; since.clear(); fingerprints.clear(); attempted.clear(); finished.clear(); cancel()
  }
  function plan() {
    const read = observation
    if (!read || !read.current()) { cancel(); return }
    let next = Infinity
    for (let i = 0; i < read.keys.length; i += 1) {
      const key = read.keys[i], started = since.get(key)
      if (started !== undefined && !attempted.has(key) && !finished.has(key) && !inFlight.has(key)) next = Math.min(next, started + dwell)
    }
    if (!Number.isFinite(next)) { cancel(); return }
    if (deadline === next) return
    cancel(); deadline = next
    cancelTimer = schedule(() => { cancelTimer = null; deadline = null; void flush() }, Math.max(0, next - now()))
  }
  async function flush() {
    if (running) return
    running = true
    const startedVersion = version
    try {
      const initial = observation
      if (!initial || !initial.current()) return
      for (let i = 0; i < initial.notifications.length; i += 1) {
        const read = observation
        if (startedVersion !== version || !read || read.scope !== initial.scope || !read.current()) return
        const notification = initial.notifications[i]
        const key = initial.keys[i], started = since.get(key)
        if (!read.keySet.has(key) || started === undefined || now() - started < dwell || attempted.has(key) || finished.has(key) || inFlight.has(key)) continue
        attempted.add(key); inFlight.add(key)
        try {
          // This is the final check immediately before each signed operation, including after a prior await.
          if (startedVersion !== version || !read.current()) return
          await read.acknowledge(notification)
          if (startedVersion === version) recordFinished(key)
        } catch { /* Retry only after visibility or notification content changes; never spin a signed-write loop. */ }
        finally { inFlight.delete(key) }
      }
    } finally { running = false; plan() }
  }
  return {
    invalidate, flush,
    observe(next: Observation) {
      if (!next.current()) { invalidate(); return }
      if (observation && observation.scope !== next.scope) invalidate()
      const keys = new Array<string>(next.notifications.length)
      const visible = new Set<string>()
      for (let i = 0; i < next.notifications.length; i += 1) {
        const key = identity(next.scope, next.notifications[i])
        keys[i] = key
        visible.add(key)
      }
      observation = { ...next, keys, keySet: visible }
      for (const key of since.keys()) if (!visible.has(key)) { since.delete(key); fingerprints.delete(key); attempted.delete(key) }
      const currentNow = next.notifications.length > 0 ? now() : 0
      for (let i = 0; i < next.notifications.length; i += 1) {
        const notification = next.notifications[i]
        const key = keys[i]
        if (!since.has(key)) since.set(key, currentNow)
        if (!sameFingerprint(fingerprints.get(key), notification)) {
          attempted.delete(key)
          fingerprints.set(key, { kind: notification.kind, text: notification.text, target: notification.target })
        }
      }
      plan()
    },
  }
}
