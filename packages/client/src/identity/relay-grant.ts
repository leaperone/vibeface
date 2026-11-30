/**
 * How long before its grant expires a session asks for a new one. The native side swaps a held grant only in its last
 * hour, since swapping reconnects the relay, so the new one has to be in hand before then.
 */
export const GRANT_RENEW_MS = 2 * 60 * 60 * 1000
/** The shortest wait between two asks, so a Node that signs short grants is not asked in a loop. */
export const GRANT_RETRY_MS = 10 * 60 * 1000

/** How long a session waits before asking again for a grant that expires at `expiresAtMs`. */
export const grantRenewDelay = (expiresAtMs: number, now: number) =>
  Math.max(GRANT_RETRY_MS, expiresAtMs - GRANT_RENEW_MS - now)
