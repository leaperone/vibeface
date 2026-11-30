import assert from 'node:assert/strict'
import test from 'node:test'
import { GRANT_RETRY_MS, grantRenewDelay } from './relay-grant.ts'

const HOUR = 60 * 60 * 1000

test('a session asks again for its relay grant once less than two hours are left', () => {
  const now = 1_000_000
  assert.equal(grantRenewDelay(now + 24 * HOUR, now), 22 * HOUR)
  assert.equal(grantRenewDelay(now + 90 * 60 * 1000, now), GRANT_RETRY_MS, 'under two hours left: soon, not in a loop')
  assert.equal(grantRenewDelay(now - HOUR, now), GRANT_RETRY_MS)
})
