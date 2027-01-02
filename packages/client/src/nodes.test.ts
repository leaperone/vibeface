import assert from 'node:assert/strict'
import test from 'node:test'
import type { ChangedEvent } from './lib/progress.ts'
import { watchNodes, type NodeInfo } from './nodes.ts'

const wait = () => new Promise(resolve => setTimeout(resolve, 20))

test('watching nodes rereads after changes, one read at a time, until stopped', async () => {
  let push: (event: ChangedEvent) => void = () => {}
  let subscribed = true
  const reads: { resolve(nodes: unknown[]): void; reject(error: Error): void }[] = []
  const applied: NodeInfo[][] = []
  const stop = watchNodes({
    rpc: () => new Promise((resolve, reject) => reads.push({ resolve: nodes => resolve({ nodes }), reject })),
    isCurrent: () => true,
    subscribe: listener => { push = listener; return () => { subscribed = false } },
  }, nodes => applied.push(nodes), 1)

  push({ type: 'records', conversation_id: 'c', value: {} })
  await wait()
  assert.equal(reads.length, 0)
  push({ type: 'invalidate' })
  push({ type: 'resync' })
  await wait()
  assert.equal(reads.length, 1)
  push({ type: 'invalidate' })
  await wait()
  assert.equal(reads.length, 1)
  reads[0].reject(new Error('offline'))
  await wait()
  assert.equal(reads.length, 2)
  reads[1].resolve([{ device_id: 'a' }])
  await wait()
  assert.deepEqual(applied, [[{ device_id: 'a' }]])

  push({ type: 'invalidate' })
  await wait()
  stop()
  assert.equal(subscribed, false)
  reads[2].resolve([])
  await wait()
  assert.equal(applied.length, 1)
})
