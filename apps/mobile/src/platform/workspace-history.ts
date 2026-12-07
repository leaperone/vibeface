import type { WorkspaceHistory, WorkspaceHistoryItem } from '@vibeface/client/workspace/types.ts'

/** Inputs already carry the server's total event order; wall-clock timestamps cannot sort them. */
function appendUnique(older: WorkspaceHistoryItem[], newer: WorkspaceHistoryItem[]) {
  const incoming = new Set<string>()
  for (let i = 0; i < newer.length; i += 1) incoming.add(newer[i].event_hash)
  const merged: WorkspaceHistoryItem[] = []
  for (let i = 0; i < older.length; i += 1) {
    if (!incoming.has(older[i].event_hash)) merged.push(older[i])
  }
  for (let i = 0; i < newer.length; i += 1) merged.push(newer[i])
  return merged
}

function mergePagesNewestFirst(pagesNewestFirst: WorkspaceHistory[]): WorkspaceHistoryItem[] {
  if (pagesNewestFirst.length === 1) return pagesNewestFirst[0].events
  const seen = new Set<string>()
  const reversed: WorkspaceHistoryItem[] = []
  for (let p = 0; p < pagesNewestFirst.length; p += 1) {
    const events = pagesNewestFirst[p].events
    for (let i = events.length - 1; i >= 0; i -= 1) {
      const event = events[i]
      if (!seen.has(event.event_hash)) {
        seen.add(event.event_hash)
        reversed.push(event)
      }
    }
  }
  reversed.reverse()
  return reversed
}

export const MAX_WORKSPACE_HISTORY_EVENTS = 2048

function trimNewest(history: WorkspaceHistory, maxEvents: number): WorkspaceHistory {
  if (history.events.length <= maxEvents) return history
  return {
    ...history,
    events: history.events.slice(-maxEvents),
    next_cursor: null,
    complete: false,
    coverage: { ...history.coverage, truncated: true },
  }
}

export function prependWorkspaceHistory(current: WorkspaceHistory, older: WorkspaceHistory, maxEvents = MAX_WORKSPACE_HISTORY_EVENTS): WorkspaceHistory {
  if (current.history_authority !== older.history_authority) throw new Error('历史已经变化，请重新加载记录。')
  const merged = appendUnique(older.events, current.events)
  if (merged.length <= maxEvents) return { ...older, events: merged }
  return {
    ...older,
    events: merged.slice(0, maxEvents),
    complete: false,
    coverage: { ...older.coverage, truncated: true },
  }
}

/** Bridge a busy interval before joining the newest page to the already loaded older window. */
export async function refreshWorkspaceHistory({ current, first, readOlder, isCurrent, maxEvents = MAX_WORKSPACE_HISTORY_EVENTS }: {
  current: WorkspaceHistory | null
  first: WorkspaceHistory
  readOlder(cursor: string): Promise<WorkspaceHistory>
  isCurrent(): boolean
  maxEvents?: number
}): Promise<WorkspaceHistory | null> {
  if (!isCurrent()) return null
  if (current && current.history_authority !== first.history_authority) return trimNewest(first, maxEvents)
  if (!current) return trimNewest(first, maxEvents)
  // Fast check: when first page already ends at current's tail with identical references, skip allocations.
  if (!first.complete && first.events.length > 0 && first.events.length <= current.events.length) {
    const offset = current.events.length - first.events.length
    let identicalTail = true
    for (let i = 0; i < first.events.length; i += 1) {
      if (current.events[offset + i] !== first.events[i]) { identicalTail = false; break }
    }
    if (identicalTail) return trimNewest(current, maxEvents)
  }
  const known = new Set<string>()
  for (let i = 0; i < current.events.length; i += 1) known.add(current.events[i].event_hash)
  const visited = new Set<string>()
  const pagesNewestFirst: WorkspaceHistory[] = [first]
  const freshSeen = new Set<string>()
  let overlap = false
  for (let i = 0; i < first.events.length; i += 1) {
    const hash = first.events[i].event_hash
    freshSeen.add(hash)
    if (known.has(hash)) overlap = true
  }
  let oldestPage = first
  while (!oldestPage.complete && freshSeen.size < maxEvents && !overlap) {
    if (!isCurrent()) return null
    const cursor = oldestPage.next_cursor
    if (!cursor || visited.has(cursor)) throw new Error('历史分页未能继续，请重新加载记录。')
    visited.add(cursor)
    const page = await readOlder(cursor)
    if (oldestPage.history_authority !== page.history_authority) throw new Error('历史已经变化，请重新加载记录。')
    pagesNewestFirst.push(page)
    oldestPage = page
    for (let i = 0; i < page.events.length; i += 1) {
      const hash = page.events[i].event_hash
      freshSeen.add(hash)
      if (known.has(hash)) overlap = true
    }
  }
  if (!isCurrent()) return null
  const freshEvents = mergePagesNewestFirst(pagesNewestFirst)
  if (oldestPage.complete || !overlap) return trimNewest({ ...oldestPage, events: freshEvents }, maxEvents)
  return trimNewest({ ...current, events: appendUnique(current.events, freshEvents) }, maxEvents)
}

/** Search destinations are real message IDs (or an explicit event hash), never a work/task ID. */
export function workspaceHistoryMatchesMessage(event: WorkspaceHistoryItem, messageId: string) {
  if (!messageId) return false
  const body = event.body
  return event.event_hash === messageId || ('message_id' in body && body.message_id === messageId) || (body.type === 'workspace_commanded' && body.command.kind === 'post_channel_message' && body.command.message_id === messageId)
}

/** Persistent scope locks also cover leaving and reopening the same composer during preparation. */
export function createWorkspaceSendActivity() {
  const activities = new Map<string, { phase: 'preparing' | 'saving'; token: object }>()
  const listeners = new Set<() => void>()
  const changed = () => { for (const listener of listeners) listener() }
  return {
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener) } },
    phase(scope: string) { return activities.get(scope)?.phase ?? null },
    acquire(scope: string) {
      if (activities.has(scope)) return null
      const token = {}
      activities.set(scope, { phase: 'preparing', token }); changed()
      return {
        saving() { if (activities.get(scope)?.token === token) { activities.set(scope, { phase: 'saving', token }); changed() } },
        release() { if (activities.get(scope)?.token === token) { activities.delete(scope); changed() } },
      }
    },
  }
}
