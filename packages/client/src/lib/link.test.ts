import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { nextLink, warmReconnect, warmReconnectBanner, type Link } from './link.ts'

const connecting = { kind: 'connecting', attempt: 1 } satisfies Link
const offline = { kind: 'offline', attempt: 1, retryInMs: 500, reason: 'closed' } satisfies Link
const ready = { entry: 'computer' }

test('warm reconnect is only the first retry on a live screen', () => {
  assert.equal(warmReconnect({ ready, phase: 'reconnecting', link: connecting }), true)
  assert.equal(warmReconnect({ ready, phase: 'reconnecting', link: offline }), true)
  assert.equal(warmReconnect({ ready, phase: 'reconnecting', link: { ...offline, attempt: 2 } }), false)
  assert.equal(warmReconnect({ ready: null, phase: 'reconnecting', link: offline }), false)
  assert.equal(warmReconnect({ ready, phase: 'ready', link: offline }), false)
  assert.equal(warmReconnect({ ready, phase: 'reconnecting', link: { kind: 'online', catchingUp: false } }), false)
})

test('a connected link can catch up and then finish', () => {
  const behind = nextLink({ kind: 'connecting', attempt: 0 }, { type: 'connected', behind: true })
  assert.deepEqual(behind, { kind: 'online', catchingUp: true })
  assert.deepEqual(nextLink(behind, { type: 'caught-up' }), { kind: 'online', catchingUp: false })
})

test('web and mobile use warmReconnect instead of copying the predicate', () => {
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const pattern = /phase === ['"]reconnecting['"] && \(link\.kind === ['"]connecting['"] \|\| link\.kind === ['"]offline['"]\) && link\.attempt <= 1/
  const offenders = [
    'apps/app/src/features/workspace/workspace-shell.tsx',
    'apps/mobile/src/data/live.tsx',
  ].filter((path) => pattern.test(readFileSync(join(root, path), 'utf8')))
  assert.deepEqual(offenders, [], 'connection screens import warmReconnect instead of copying it')
})

test('warm reconnect banner names the queued and cached-record cases', () => {
  assert.equal(warmReconnectBanner(), '正在恢复连接，显示最近记录')
  assert.equal(warmReconnectBanner(null), '正在恢复连接，显示最近记录')
  assert.equal(warmReconnectBanner(2), '恢复连接中，排队第 2 位')
})
