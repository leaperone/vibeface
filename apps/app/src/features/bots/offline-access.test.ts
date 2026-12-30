import assert from 'node:assert/strict'
import test from 'node:test'
import { canUseOfflineBotHome, type OfflineBotHomeInput } from './offline-access.ts'

const baseValid: OfflineBotHomeInput = {
  pathname: '/',
  ready: false,
  accessKind: 'resuming',
  phase: 'reconnecting',
  savedEntries: 1,
  joining: false,
  recovery: false,
  recovered: false,
  identityDeviceId: 'dev-1',
  displayScope: {
    network_id: 'net-1',
    device_id: 'dev-1',
    entry_device_id: 'node-1',
  },
}

test('allows offline Bot home for authenticated cached network on /', () => {
  assert.equal(canUseOfflineBotHome(baseValid), true)
  assert.equal(canUseOfflineBotHome({ ...baseValid, pathname: '/chat' }), false)
  assert.equal(
    canUseOfflineBotHome({ ...baseValid, accessKind: 'loading', phase: 'connecting' }),
    true,
  )
})

test('blocks non-home routes and unauthenticated or invalid identity states', () => {
  assert.equal(canUseOfflineBotHome({ ...baseValid, pathname: '/tickets' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, pathname: '/devices' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, pathname: '/settings' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, ready: true }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, accessKind: 'auth' }), false)
  assert.equal(
    canUseOfflineBotHome({ ...baseValid, accessKind: 'loading', phase: 'connecting', savedEntries: 0 }),
    false,
  )
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'removed' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'blocked' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'key_lost' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'unpaired' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'disconnected' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, phase: 'initializing' }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, joining: true }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, recovery: true }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, recovered: true }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, displayScope: null }), false)
  assert.equal(canUseOfflineBotHome({ ...baseValid, identityDeviceId: 'dev-other' }), false)
})
