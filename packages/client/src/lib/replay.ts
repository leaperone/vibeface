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
export const keepsRead = (replay: Replay | undefined, previousScope: string | null, scope: string) =>
  (replay === 'events' || replay === 'none') && previousScope !== null && previousScope === scope
