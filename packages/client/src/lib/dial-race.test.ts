import assert from 'node:assert/strict'
import test from 'node:test'
import { firstOpen, RACE_HEAD_START_MS } from './dial-race.ts'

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
