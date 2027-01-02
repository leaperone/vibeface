import assert from 'node:assert/strict'
import test from 'node:test'
import { connectionHops } from './node-settings.ts'

const entry = { kind: 'gateway', device_id: 'a'.repeat(64), address: 'https://gate.example' } as const
const hops = (session_path: unknown) => connectionHops(async () => ({ nodes: [], session_path }), { entry, client: '这台手机', node: '书房电脑', nameFor: () => undefined })

test('a session the gateway forwards over the Node attach shows the forwarding node', async () => {
  assert.deepEqual(await hops({ kind: 'gateway', checked_at_ms: 1 }), [
    { name: '这台手机' },
    { name: '转发节点', via: '加密转发', address: entry.address },
    { name: '书房电脑', via: '直连' },
  ])
})

test('only a session at the Node itself is direct', async () => {
  assert.deepEqual(await hops({ kind: 'websocket', checked_at_ms: 1 }), [{ name: '这台手机' }, { name: '书房电脑', via: '直连', address: entry.address }])
  assert.equal((await hops(null))[1].via, '传输方式未知')
})
