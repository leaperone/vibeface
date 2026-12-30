import assert from 'node:assert/strict'
import test from 'node:test'
import { firstOpen, MAX_CONCURRENT_RACE, RACE_FALLBACK_DELAY_MS, RACE_HEAD_START_MS, takeDialBatch, withFallbackRelays } from './dial-race.ts'
import type { Entrance } from './entrances.ts'
import type { ConnectionEntry } from './node.ts'

type Dial = { way: string; signal: AbortSignal; resolve(): void; reject(error: Error): void; channel: { closed: boolean; close(): void } }
function dialer() {
  const dials: Dial[] = []
  const dial = (way: string, signal: AbortSignal) => new Promise<Dial['channel']>((resolve, reject) => {
    const channel = { closed: false, close() { channel.closed = true } }
    dials.push({ way, signal, resolve: () => resolve(channel), reject, channel })
  })
  return { dials, dial }
}
const tick = () => new Promise(resolve => setImmediate(resolve))
const ways = [{ way: 'lan', delayMs: 0 }, { way: 'gateway', delayMs: RACE_HEAD_START_MS }]

test('the Gateway starts after the head start, the first to open is kept and the other is aborted', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const { dials, dial } = dialer()
  const race = firstOpen(ways, dial)
  assert.deepEqual(dials.map(item => item.way), ['lan'])
  t.mock.timers.tick(RACE_HEAD_START_MS)
  assert.deepEqual(dials.map(item => item.way), ['lan', 'gateway'])
  dials[1].resolve()
  const won = await race
  assert.equal(won.way, 'gateway')
  assert.equal(dials[0].signal.aborted, true, 'the LAN dial is cancelled')
  assert.equal(dials[1].signal.aborted, false)
  // The loser opening anyway is closed at once, so only one session remains.
  dials[0].resolve(); await tick()
  assert.equal(dials[0].channel.closed, true)
  assert.equal(won.channel.closed, false)
})

test('a LAN that opens within its head start never starts the Gateway', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const { dials, dial } = dialer()
  const race = firstOpen(ways, dial)
  dials[0].resolve()
  assert.equal((await race).way, 'lan')
  t.mock.timers.tick(RACE_HEAD_START_MS * 4)
  assert.deepEqual(dials.map(item => item.way), ['lan'])
})

test('a LAN that fails early starts the Gateway without waiting; both failing rejects', async () => {
  const { dials, dial } = dialer()
  const race = firstOpen(ways, dial)
  dials[0].reject(new Error('lan down')); await tick()
  assert.deepEqual(dials.map(item => item.way), ['lan', 'gateway'])
  dials[1].reject(new Error('gateway down'))
  await assert.rejects(race, /gateway down/)
})

test('aborting the caller aborts every dial, the winner included', async () => {
  const { dials, dial } = dialer()
  const caller = new AbortController()
  const race = firstOpen([{ way: 'lan', delayMs: 0 }], dial, caller.signal)
  dials[0].resolve(); await race
  caller.abort()
  assert.equal(dials[0].signal.aborted, true)
})

test('aborting the caller mid-race settles immediately without dialing later tiers', async (t) => {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  const { dials, dial } = dialer()
  const caller = new AbortController()
  const tiered = [
    { way: 'head', delayMs: 0 },
    { way: 'tier1', delayMs: RACE_HEAD_START_MS },
    { way: 'tier2', delayMs: RACE_FALLBACK_DELAY_MS },
  ]
  const race = firstOpen(tiered, dial, caller.signal)
  assert.deepEqual(dials.map(item => item.way), ['head'])
  caller.abort()
  await assert.rejects(race, /已取消/)
  assert.equal(dials[0].signal.aborted, true)
  dials[0].reject(new Error('aborted')); await tick()
  t.mock.timers.tick(RACE_FALLBACK_DELAY_MS * 2)
  assert.deepEqual(dials.map(item => item.way), ['head'], 'later tiers must never start after abort')
})

test('early head failure starts the entire next delay tier together without waiting', async () => {
  const { dials, dial } = dialer()
  const tiered = [
    { way: 'head', delayMs: 0 },
    { way: 'gw-head', delayMs: RACE_HEAD_START_MS },
    { way: 'public-peer', delayMs: RACE_HEAD_START_MS },
    { way: 'fallback-relay', delayMs: RACE_FALLBACK_DELAY_MS },
  ]
  const race = firstOpen(tiered, dial)
  assert.deepEqual(dials.map(item => item.way), ['head'])
  dials[0].reject(new Error('head refused')); await tick()
  assert.deepEqual(dials.map(item => item.way), ['head', 'gw-head', 'public-peer'])
  dials[1].reject(new Error('gw down')); await tick()
  assert.deepEqual(dials.map(item => item.way), ['head', 'gw-head', 'public-peer'], 'still waits while peer in same tier is in flight')
  dials[2].reject(new Error('peer down')); await tick()
  assert.deepEqual(dials.map(item => item.way), ['head', 'gw-head', 'public-peer', 'fallback-relay'])
  dials[3].resolve()
  assert.equal((await race).way, 'fallback-relay')
})

test('takeDialBatch races head at 0ms, same-node gateway and fast cross-node ways at 250ms, and fallbacks at 750ms', () => {
  const nodeA = 'a'.repeat(64), nodeB = 'b'.repeat(64), nodeC = 'c'.repeat(64), nodeD = 'd'.repeat(64)
  const entrances: Entrance[] = [
    { device_id: nodeA, seq: 1, gateway_url: 'https://a.example.com', public: true, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: 'https://b.example.com', public: true, direct: [], last_ok_ms: 20 },
    { device_id: nodeC, seq: 1, gateway_url: 'http://192.168.1.9:4790', public: false, direct: [], last_ok_ms: 15 },
    { device_id: nodeD, seq: 1, gateway_url: null, public: false, direct: [], last_ok_ms: 5 },
  ]
  const remaining: ConnectionEntry[] = [
    { kind: 'lan', addrs: ['192.168.1.2:7001'], device_id: nodeA },
    { kind: 'gateway', address: 'https://a.example.com', device_id: nodeA },
    { kind: 'gateway', address: 'https://b.example.com', device_id: nodeB },
    { kind: 'gateway', address: 'http://192.168.1.9:4790', device_id: nodeC },
    { kind: 'gateway', address: 'https://relay.example.com', device_id: nodeA },
    { kind: 'gateway', address: 'https://relay.example.com', device_id: nodeD },
  ]
  const { batch, rest } = takeDialBatch(remaining, entrances)
  assert.deepEqual(rest, [])
  assert.deepEqual(
    batch.map(item => [item.entry.kind === 'lan' ? `lan:${item.entry.device_id[0]}` : `${item.entry.address}:${item.entry.device_id[0]}`, item.delayMs]),
    [
      ['lan:a', 0],
      ['https://a.example.com:a', RACE_HEAD_START_MS],
      ['https://b.example.com:b', RACE_HEAD_START_MS],
      ['http://192.168.1.9:4790:c', RACE_FALLBACK_DELAY_MS],
      ['https://relay.example.com:d', RACE_FALLBACK_DELAY_MS],
      ['https://relay.example.com:a', RACE_FALLBACK_DELAY_MS],
    ],
  )
})

test('takeDialBatch caps concurrency and leaves overflow in rest while preferring distinct nodes', () => {
  const ids = Array.from({ length: 8 }, (_, index) => index.toString(16).repeat(64))
  const entrances: Entrance[] = ids.map((device_id, index) => ({
    device_id, seq: 1, gateway_url: `https://n${index}.example.com`, public: true, direct: [], last_ok_ms: 100 - index,
  }))
  const remaining: ConnectionEntry[] = ids.map((device_id, index) => ({
    kind: 'gateway', address: `https://n${index}.example.com`, device_id,
  }))
  const { batch, rest } = takeDialBatch(remaining, entrances)
  assert.equal(batch.length, MAX_CONCURRENT_RACE)
  assert.equal(rest.length, 2)
  assert.deepEqual(batch.map(item => item.delayMs), [0, RACE_HEAD_START_MS, RACE_HEAD_START_MS, RACE_FALLBACK_DELAY_MS, RACE_FALLBACK_DELAY_MS, RACE_FALLBACK_DELAY_MS])
  assert.deepEqual(rest.map(item => item.device_id[0]), ['6', '7'])
})

test('withFallbackRelays appends target and other member relays by recency without duplicates', () => {
  const nodeA = 'a'.repeat(64), nodeB = 'b'.repeat(64), nodeC = 'c'.repeat(64), gw = 'f'.repeat(64)
  const entrances: Entrance[] = [
    { device_id: nodeA, seq: 1, gateway_url: null, public: false, direct: [], last_ok_ms: 10 },
    { device_id: nodeB, seq: 1, gateway_url: null, public: false, direct: [], last_ok_ms: 5 },
    { device_id: nodeC, seq: 1, gateway_url: 'https://c.example.com', public: true, direct: [], last_ok_ms: 30 },
  ]
  const base: ConnectionEntry[] = [
    { kind: 'lan', addrs: ['192.168.1.2:7001'], device_id: nodeA },
    { kind: 'gateway', address: 'https://c.example.com', device_id: nodeC },
    { kind: 'gateway', address: 'https://gw.example.com', device_id: nodeA },
  ]
  const expanded = withFallbackRelays(base, {
    entrances,
    targetDeviceId: nodeA,
    gateways: [{ device_id: gw, url: 'https://gw.example.com' }],
    accessGateway: 'https://node.vibeface.dev',
  })
  assert.deepEqual(
    expanded.map(item => item.kind === 'lan' ? `lan:${item.device_id[0]}` : `${item.address}:${item.device_id[0]}`),
    [
      'lan:a',
      'https://c.example.com:c',
      'https://gw.example.com:a',
      'https://node.vibeface.dev:a',
      'https://gw.example.com:c',
      'https://node.vibeface.dev:c',
      'https://gw.example.com:b',
      'https://node.vibeface.dev:b',
    ],
  )
})

test('takeDialBatch races a known public fallback at 250ms behind a private LAN web address and races stored LAN behind a relay', () => {
  const nodeA = 'a'.repeat(64)
  const entrances: Entrance[] = [
    { device_id: nodeA, seq: 1, gateway_url: 'http://computer.example.invalid:4790', public: false, direct: ['192.0.2.5:7001'], last_ok_ms: 10 },
  ]
  const privateHead: ConnectionEntry[] = [
    { kind: 'gateway', address: 'http://computer.example.invalid:4790', device_id: nodeA },
    { kind: 'gateway', address: 'https://node.vibeface.dev', device_id: nodeA },
  ]
  const privateBatch = takeDialBatch(privateHead, entrances).batch
  assert.deepEqual(
    privateBatch.map(item => [item.entry.kind === 'gateway' ? item.entry.address : 'lan', item.delayMs]),
    [
      ['http://computer.example.invalid:4790', 0],
      ['https://node.vibeface.dev', RACE_HEAD_START_MS],
    ],
  )

  const relayHead: ConnectionEntry[] = [
    { kind: 'gateway', address: 'https://node.vibeface.dev', device_id: nodeA },
    { kind: 'lan', addrs: ['192.0.2.5:7001'], device_id: nodeA },
  ]
  const relayBatch = takeDialBatch(relayHead, entrances).batch
  assert.deepEqual(
    relayBatch.map(item => [item.entry.kind === 'gateway' ? item.entry.address : 'lan', item.delayMs]),
    [
      ['https://node.vibeface.dev', 0],
      ['lan', RACE_HEAD_START_MS],
    ],
  )
})
