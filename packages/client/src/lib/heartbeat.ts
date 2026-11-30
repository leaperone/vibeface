/** How often a quiet session asks the Node something small. */
export const HEARTBEAT_MS = 20_000
/** No frame for this long and the session is taken as gone, though no close ever arrived. */
export const SILENCE_MS = 45_000
/** How often the clock is checked; ticks this far apart mean the runtime was suspended or throttled. */
export const HEARTBEAT_TICK_MS = 5_000

export type Heartbeat = { tick(now: number, lastFrameAt: number): 'close' | 'ping' | 'wait'; answered(): void }

/**
 * One session's heartbeat. A tick long after the last means timers did not run, as in a background tab or a suspended
 * app: silence is then counted from that tick, not from before the pause. A ping still unanswered is not sent again.
 */
export function heartbeat(startedAt: number): Heartbeat {
  let lastTick = startedAt, resumedAt = startedAt, lastPing = startedAt, pinging = false
  return {
    tick(now, lastFrameAt) {
      if (now - lastTick > HEARTBEAT_TICK_MS * 3) resumedAt = now
      lastTick = now
      if (now - Math.max(lastFrameAt, resumedAt) >= SILENCE_MS) return 'close'
      if (pinging || now - Math.max(lastFrameAt, lastPing) < HEARTBEAT_MS) return 'wait'
      pinging = true; lastPing = now
      return 'ping'
    },
    answered() { pinging = false },
  }
}
