import assert from 'node:assert/strict'
import test from 'node:test'
import { HEARTBEAT_MS, HEARTBEAT_TICK_MS, SILENCE_MS, heartbeat } from './heartbeat.ts'

/** Ticks every HEARTBEAT_TICK_MS from `from` to `to`, returning each non-wait verdict with its time. */
function run(beat: ReturnType<typeof heartbeat>, from: number, to: number, lastFrameAt: () => number) {
  const seen: [number, string][] = []
  for (let now = from; now <= to; now += HEARTBEAT_TICK_MS) {
    const verdict = beat.tick(now, lastFrameAt())
    if (verdict !== 'wait') seen.push([now, verdict])
  }
  return seen
}

test('a quiet session is pinged once after 20 seconds and closed after 45 seconds of silence', () => {
  const beat = heartbeat(0)
  assert.deepEqual(run(beat, HEARTBEAT_TICK_MS, SILENCE_MS, () => 0), [[HEARTBEAT_MS, 'ping'], [SILENCE_MS, 'close']])
})

test('any frame from the Node keeps the session open', () => {
  const beat = heartbeat(0)
  let last = 0
  for (let now = HEARTBEAT_TICK_MS; now <= 120_000; now += HEARTBEAT_TICK_MS) {
    const verdict = beat.tick(now, last)
    assert.notEqual(verdict, 'close')
    if (verdict === 'ping') { last = now + 100; beat.answered() }
  }
})

test('a ping still unanswered is not sent again', () => {
  const beat = heartbeat(0)
  const verdicts = run(beat, HEARTBEAT_TICK_MS, SILENCE_MS - HEARTBEAT_TICK_MS, () => 0).map(([, verdict]) => verdict)
  assert.deepEqual(verdicts, ['ping'])
})

test('timers that did not run, as when suspended, count silence from the resume', () => {
  const beat = heartbeat(0)
  assert.equal(beat.tick(HEARTBEAT_TICK_MS, 0), 'wait')
  // Five minutes without a tick: not taken as five minutes of silence.
  assert.deepEqual(run(beat, 300_000, 300_000 + SILENCE_MS, () => 0), [[300_000, 'ping'], [300_000 + SILENCE_MS, 'close']])
})
