import assert from 'node:assert/strict'
import test from 'node:test'
import type { ChangedEvent } from './progress.ts'
import { absorbPush, behind, hold, keepsRead, type Vector } from './replay.ts'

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
