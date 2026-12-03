import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import type { ChangedEvent } from './progress.ts'
import { absorbPush, behind, catchUpParams, hold, keepsRead, noteNotices, readFinished, settle, type Vector } from './replay.ts'

test('a push moves the vector past the event it carries, never back', () => {
  const seen: Vector = { a: 3 }
  absorbPush(seen, { type: 'records', author: 'a', seq: 5 })
  absorbPush(seen, { type: 'records', author: 'b', seq: 1 })
  absorbPush(seen, { type: 'records', author: 'a', seq: 4 })
  absorbPush(seen, { type: 'records' })
  absorbPush(seen, { author: 'c', seq: '2' })
  assert.deepEqual(seen, { a: 5, b: 1 })
  assert.equal(behind(seen, { a: 4, b: 1 }), true, 'an entry without the pushed event is behind')
  assert.equal(behind(seen, { a: 5, b: 1 }), false)
})

test('a replaying reconnect keeps the full read of the same scope; resync or another scope reads again', () => {
  assert.equal(keepsRead('events', 'scope', 'scope'), true)
  assert.equal(keepsRead('none', 'scope', 'scope'), true)
  assert.equal(keepsRead('resync', 'scope', 'scope'), false)
  assert.equal(keepsRead(undefined, 'scope', 'scope'), false)
  assert.equal(keepsRead('events', null, 'scope'), false, 'no finished read to keep')
  assert.equal(keepsRead('events', 'scope', 'other entry'), false)
})

test('pushes held past the limit become one resync', () => {
  const backlog: ChangedEvent[] = []
  hold(backlog, { type: 'invalidate' }, 2)
  hold(backlog, { type: 'invalidate', conversation_id: 'c' }, 2)
  assert.equal(backlog.length, 2)
  hold(backlog, { type: 'invalidate' }, 2)
  assert.deepEqual(backlog, [{ type: 'resync' }])
})

test('a replaying answer leaves the vector to the pushes; a resync or nothing missed takes the answer', () => {
  const seen: Vector = { a: 3 }
  settle(seen, 'events', { a: 6 })
  assert.deepEqual(seen, { a: 3 }, 'events 4 to 6 are still on their way')
  absorbPush(seen, { author: 'a', seq: 4 })
  assert.deepEqual(seen, { a: 4 })
  settle(seen, 'resync', { a: 6 })
  assert.deepEqual(seen, { a: 6 })
  settle(seen, 'none', { a: 6, b: 1 })
  assert.deepEqual(seen, { a: 6, b: 1 })
})

test('notices keep the latest count of one boot and take a new boot whole', () => {
  let held = noteNotices(undefined, { boot: 'x', n: 2 })
  held = noteNotices(held, { boot: 'x', n: 1 })
  assert.deepEqual(held, { boot: 'x', n: 2 }, 'a late push does not move it back')
  held = noteNotices(held, { boot: 'y', n: 0 })
  assert.deepEqual(held, { boot: 'y', n: 0 })
  assert.equal(noteNotices(held, { boot: 'y', n: '3' }), held)
  assert.equal(noteNotices(held, undefined), held)
})

test('a read is finished only with no refresh scheduled or running and no push still applying', () => {
  const done = { initialRead: true, refreshing: false, refreshScheduled: false, pushReads: 0 }
  assert.equal(readFinished(done), true)
  assert.equal(readFinished({ ...done, initialRead: false }), false)
  assert.equal(readFinished({ ...done, refreshing: true }), false)
  assert.equal(readFinished({ ...done, refreshScheduled: true }), false)
  assert.equal(readFinished({ ...done, pushReads: 1 }), false)
})

test('a catch-up check carries the vector alone, so a notice still on its way asks for no reread', () => {
  const seen: Vector = { a: 3 }
  const params = catchUpParams(seen)
  assert.deepEqual(params, { vector: { a: 3 } })
  seen.a = 4
  assert.deepEqual(params.vector, { a: 3 }, 'a copy, not the live watermark')
})

test('absorb stays file-local; callers go through settle and absorbPush', () => {
  const source = readFileSync(new URL('./replay.ts', import.meta.url), 'utf8')
  assert.equal(/^export function absorb\b/m.test(source), false)
  assert.match(source, /^function absorb\(/m)
})
