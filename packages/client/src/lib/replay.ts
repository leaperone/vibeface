import type { ChangedEvent } from './progress.ts'
import type { Replay } from './node.ts'

/** The highest event seq this device has seen from each author. */
export type Vector = Record<string, number>

/** Whether `seen` holds an event the entry's `vector` does not, so the page shows 同步中. */
export function behind(seen: Vector, vector: unknown): boolean {
  if (!vector || typeof vector !== 'object') return false
  const have = vector as Vector
  return Object.entries(seen).some(([author, seq]) => !(typeof have[author] === 'number' && have[author] >= seq))
}

export function absorb(seen: Vector, vector: unknown) {
  if (!vector || typeof vector !== 'object') return
  for (const [author, seq] of Object.entries(vector as Vector)) if (typeof seq === 'number' && !(seen[author] >= seq)) seen[author] = seq
}

/**
 * Takes the subscribe answer's vector unless the Node replays events: those arrive after the answer, and only each
 * applied push may move `seen` past what it carries. After `resync` or `none` the full read covers the answer.
 */
export function settle(seen: Vector, replay: Replay, vector: unknown) {
  if (replay !== 'events') absorb(seen, vector)
}

/** The Node's count of changes that are not DAG events (work, jobs, reloads); `boot` changes when it restarts. */
export type Notices = { boot: string; n: number }

/** The later of `held` and the notices `value` carries; another boot replaces the held one. */
export function noteNotices(held: Notices | undefined, value: unknown): Notices | undefined {
  if (!value || typeof value !== 'object') return held
  const { boot, n } = value as { boot?: unknown; n?: unknown }
  if (typeof boot !== 'string' || !Number.isSafeInteger(n)) return held
  return held && held.boot === boot && held.n >= (n as number) ? held : { boot, n: n as number }
}

/**
 * A check whether the entry caught up sends no notices: one still on its way would make the Node ask for a full
 * reread every time. Its answer's notices are not noted either, so a notice lost with the connection still shows.
 */
export const catchUpParams = (seen: Vector) => ({ vector: { ...seen } })

/** A push names the event it carries; once applied, the next subscribe need not have it replayed. */
export function absorbPush(seen: Vector, payload: unknown) {
  if (!payload || typeof payload !== 'object') return
  const { author, seq } = payload as { author?: unknown; seq?: unknown }
  if (typeof author === 'string' && Number.isSafeInteger(seq)) absorb(seen, { [author]: seq })
}

/** Holds `event` for listeners not subscribed yet; past `limit` one resync stands for them all. */
export function hold(backlog: ChangedEvent[], event: ChangedEvent, limit: number) {
  if (backlog.length < limit) backlog.push(event)
  else backlog.splice(0, backlog.length, { type: 'resync' })
}

/**
 * Whether a new session may keep what the previous one fully read: the Node replays everything after this device's
 * vector, and the read was of the same scope (network, device, principal and entry Node).
 */
/**
 * Whether the session ending now finished its read: none still waits on a scheduled refresh, a running read, or
 * the records or reload a push started. A push already moved the vector, so the next session would not replay it.
 */
export const readFinished = (state: { initialRead: boolean; refreshing: boolean; refreshScheduled: boolean; pushReads: number }) =>
  state.initialRead && !state.refreshing && !state.refreshScheduled && state.pushReads === 0

export const keepsRead = (replay: Replay | undefined, previousScope: string | null, scope: string) =>
  (replay === 'events' || replay === 'none') && previousScope !== null && previousScope === scope
