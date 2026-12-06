import type { WorkspaceHistory, WorkspaceHistoryItem } from '@vibeface/client/workspace/types.ts'

/** Inputs already carry the server's total event order; wall-clock timestamps cannot sort them. */
function appendUnique(older: WorkspaceHistoryItem[], newer: WorkspaceHistoryItem[]) {
  const incoming = new Set(newer.map(event => event.event_hash))
  return [...older.filter(event => !incoming.has(event.event_hash)), ...newer]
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
  let fresh = first
  const known = new Set(current?.events.map(event => event.event_hash) ?? [])
  const visited = new Set<string>()
  while (current && !fresh.complete && fresh.events.length < maxEvents && !fresh.events.some(event => known.has(event.event_hash))) {
    if (!isCurrent()) return null
    const cursor = fresh.next_cursor
    if (!cursor || visited.has(cursor)) throw new Error('历史分页未能继续，请重新加载记录。')
    visited.add(cursor)
    const page = await readOlder(cursor)
    if (fresh.history_authority !== page.history_authority) throw new Error('历史已经变化，请重新加载记录。')
    fresh = { ...page, events: appendUnique(page.events, fresh.events) }
  }
  if (!isCurrent()) return null
  if (!current || fresh.complete || !fresh.events.some(event => known.has(event.event_hash))) return trimNewest(fresh, maxEvents)
  return trimNewest({ ...current, events: appendUnique(current.events, fresh.events) }, maxEvents)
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
