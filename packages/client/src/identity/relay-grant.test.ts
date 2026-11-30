import assert from 'node:assert/strict'
import test from 'node:test'
import { GRANT_RETRY_MS, type HeldGrant, grantRenewDelay, renewGrant } from './relay-grant.ts'

const HOUR = 60 * 60 * 1000

test('a session asks again for its relay grant once less than two hours are left', () => {
  assert.equal(grantRenewDelay(24 * HOUR), 22 * HOUR)
  assert.equal(grantRenewDelay(90 * 60 * 1000), GRANT_RETRY_MS, 'under two hours left: soon, not in a loop')
  assert.equal(grantRenewDelay(-HOUR), GRANT_RETRY_MS)
})

/** A renewal driven by hand: each ask is answered by the test, each timer fired by it. */
function harness(now = 0) {
  const asks: { resolve: (value: Record<string, unknown>) => void; reject: (error: Error) => void }[] = []
  const timers: { ms: number; run: () => void; cancelled: boolean }[] = []
  const kept: HeldGrant[] = []
  let current = true
  const cancel = renewGrant(
    () => new Promise((resolve, reject) => { asks.push({ resolve, reject }) }),
    () => current,
    grant => { kept.push(grant) },
    () => now,
    (run, ms) => { const timer = { ms, run, cancelled: false }; timers.push(timer); return () => { timer.cancelled = true } },
  )
  return { asks, timers, kept, cancel, end: () => { current = false } }
}
const settle = () => new Promise(resolve => setImmediate(resolve))
const answer = (expiresAtMs: number, nodeNowMs: number) => ({ relay_url: 'https://relay.example/', grant: 'token', expires_at_ms: expiresAtMs, now_ms: nodeNowMs })

test('a grant expires and renews on this device clock, whatever the Node clock says', async () => {
  const renewal = harness(1_000)
  // The Node clock runs five hours ahead of this one.
  renewal.asks[0].resolve(answer(5 * HOUR + 24 * HOUR, 5 * HOUR))
  await settle()
  assert.deepEqual(renewal.kept, [{ url: 'https://relay.example/', token: 'token', expiresAt: 1_000 + 24 * HOUR }])
  assert.equal(renewal.timers[0].ms, 22 * HOUR)
  renewal.timers[0].run()
  assert.equal(renewal.asks.length, 2, 'the timer asks again')
})

test('a failed ask is tried again after the retry wait', async () => {
  const renewal = harness()
  renewal.asks[0].reject(new Error('timeout'))
  await settle()
  assert.equal(renewal.kept.length, 0)
  assert.equal(renewal.timers[0].ms, GRANT_RETRY_MS)
  renewal.timers[0].run()
  renewal.asks[1].resolve(answer(24 * HOUR, 0))
  await settle()
  assert.equal(renewal.kept.length, 1)
})

test('a Node running no relay is not asked again', async () => {
  const renewal = harness()
  renewal.asks[0].resolve({ relay_url: null, grant: null, expires_at_ms: null, now_ms: 0 })
  await settle()
  assert.deepEqual(renewal.kept, [{ url: null, token: null, expiresAt: GRANT_RETRY_MS }])
  assert.equal(renewal.timers.length, 0)
})

test('a cancelled renewal or an ended session keeps nothing and schedules nothing', async () => {
  const cancelled = harness()
  cancelled.asks[0].resolve(answer(24 * HOUR, 0))
  await settle()
  cancelled.cancel()
  assert.equal(cancelled.timers[0].cancelled, true)
  const answered = harness()
  answered.cancel()
  answered.asks[0].resolve(answer(24 * HOUR, 0))
  await settle()
  assert.deepEqual([answered.kept.length, answered.timers.length], [0, 0])
  const ended = harness()
  ended.end()
  ended.asks[0].reject(new Error('closed'))
  await settle()
  assert.equal(ended.timers.length, 0, 'a failure after the session changed is not retried')
})
