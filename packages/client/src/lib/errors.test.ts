import assert from 'node:assert/strict'
import test from 'node:test'
import { humanError, spentInviteText } from './errors.ts'

test('work ticket errors do not suggest replacing a join link', () => {
  assert.match(humanError('ticket not found'), /工单.*同步/)
  assert.doesNotMatch(humanError('invalid ticket title'), /加入链接/)
  assert.doesNotMatch(humanError('ticket_get: service unavailable'), /加入链接/)
})

test('invitation errors still explain how to rejoin', () => {
  for (const message of ['invalid ticket secret', 'ticket encoding is invalid', 'ticket content is invalid',
    'unsupported or trailing ticket content', 'not a Vibeface ticket', 'invalid invite link']) {
    assert.match(humanError(message), /加入链接/)
  }
  assert.equal(humanError('ticket has expired'), spentInviteText)
})

test('an uncertain cancellation does not imply another dispatch', () => {
  const message = humanError('remote write outcome unknown; query ticket_get before retrying', 'outcome_unknown', '取消工单')
  assert.match(message, /工单.*结果/)
  assert.doesNotMatch(message, /派发|加入链接/)
})
