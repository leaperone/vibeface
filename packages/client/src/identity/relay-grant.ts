import type { RelayGrant } from '../lib/node.ts'

/**
 * How long before its grant expires a session asks for a new one. The native side swaps a held grant only in its last
 * hour, since swapping reconnects the relay, so the new one has to be in hand before then.
 */
export const GRANT_RENEW_MS = 2 * 60 * 60 * 1000
/** The shortest wait between two asks, so a Node that signs short grants or keeps failing is not asked in a loop. */
export const GRANT_RETRY_MS = 10 * 60 * 1000

/** How long a session waits before asking again for a grant that admits for `ttlMs` more. */
export const grantRenewDelay = (ttlMs: number) => Math.max(GRANT_RETRY_MS, ttlMs - GRANT_RENEW_MS)

export type HeldGrant = RelayGrant & { expiresAt: number }
/** Runs `run` after `ms`, returning what cancels it. */
export type Schedule = (run: () => void, ms: number) => () => void
const later: Schedule = (run, ms) => { const timer = setTimeout(run, ms); return () => clearTimeout(timer) }

/**
 * Asks for a relay grant now and again before each one expires, until the returned function cancels it or `isCurrent` turns false. The expiry
 * is kept on this device's clock: the Node's `expires_at_ms` is measured from its own `now_ms`, since the two clocks
 * can disagree by more than the renewal margin.
 */
export function renewGrant(
  ask: () => Promise<Record<string, unknown>>,
  isCurrent: () => boolean,
  keep: (grant: HeldGrant) => void,
  now: () => number = Date.now,
  schedule: Schedule = later,
): () => void {
  let unschedule: (() => void) | null = null, cancelled = false
  const live = () => !cancelled && isCurrent()
  const run = async () => {
    unschedule = null
    let delay: number | null
    try {
      const result = await ask()
      if (!live()) return
      const url = typeof result.relay_url === 'string' ? result.relay_url : null, token = typeof result.grant === 'string' ? result.grant : null
      const ttl = token !== null && typeof result.expires_at_ms === 'number' && typeof result.now_ms === 'number' ? result.expires_at_ms - result.now_ms : null
      // Without a grant the native dial still goes through the Node's home relay, which works when that relay is open.
      keep({ url, token, expiresAt: now() + (ttl ?? GRANT_RETRY_MS) })
      delay = ttl === null ? null : grantRenewDelay(ttl)
    } catch {
      if (!live()) return
      delay = GRANT_RETRY_MS
    }
    if (delay !== null) unschedule = schedule(() => { void run() }, delay)
  }
  void run()
  return () => { cancelled = true; unschedule?.() }
}
