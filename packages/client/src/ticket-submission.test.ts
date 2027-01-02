import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import {
  UNSET_TICKET_AGENT,
  UNSET_TICKET_NODE,
  canExplicitReconcile,
  canManualResubmit,
  createTicketScope,
  createTicketSubmissionStore,
  freezeTicketRequest,
  isTicketSubmissionBusy,
  isTicketSubmissionGuarded,
  isUncertainTicketWriteError,
  ticketAgentSelectOptions,
  ticketCopy,
  ticketFilterOptions,
  ticketNodeSelectOptions,
  ticketRetryScope,
  type TicketSubmissionConnection,
} from './ticket-submission.ts'
import type { RpcCaller, TicketDetail, TicketSummary } from './tickets.ts'

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

function makeConnection(
  networkId: string,
  generation: number,
  rpc: RpcCaller,
): { connection: TicketSubmissionConnection; invalidate: () => void } {
  let current = true
  return {
    connection: {
      networkId,
      generation,
      isCurrent: () => current,
      rpc,
    },
    invalidate: () => {
      current = false
    },
  }
}

function makeTicket(overrides: Partial<TicketDetail> = {}): TicketDetail {
  return {
    ticket_id: `tkt-${'a'.repeat(64)}`,
    call_ref: 'ref-1',
    title: 'Run tests',
    prompt: 'pnpm test',
    target_node: 'node-b',
    dispatcher: 'client-1',
    agent: 'codex',
    model: null,
    cwd: '/repo',
    state: 'open',
    outcome: null,
    result_text: '',
    failure_reason: null,
    cancel_reason: null,
    created_at_ms: 1000,
    updated_at_ms: 1000,
    finished_at_ms: null,
    ...overrides,
  }
}

test('freezes exact payload including target_node and call_ref before first dispatch and survives generation interruption', async () => {
  let refCounter = 0
  const store = createTicketSubmissionStore({
    callRefFactory: () => `ref-${++refCounter}`,
  })
  const scope = createTicketScope('net-1')
  const createCall = deferred<TicketDetail>()
  const rpcCalls: Array<{ method: string; params: Record<string, unknown> }> = []

  const gen1 = makeConnection('net-1', 1, async (method, params) => {
    rpcCalls.push({ method, params })
    return createCall.promise
  })

  const input = {
    title: '  Deploy check  ',
    prompt: '  Run checks  ',
    cwd: '  /repo  ',
    target_node: 'node-b',
    agent: 'codex',
    model: 'o3',
  }

  const submitPromise = store.submit(scope, gen1.connection, input)

  // Synchronously frozen and locked BEFORE RPC settles.
  const during = store.getEntry(scope)
  assert.equal(during.kind, 'submitting')
  assert.equal(isTicketSubmissionBusy(during), true)
  assert.equal(isTicketSubmissionGuarded(during), true)
  if (during.kind === 'submitting') {
    assert.equal(during.request.call_ref, 'ref-1')
    assert.equal(during.request.target_node, 'node-b')
    assert.equal(during.request.title, 'Deploy check')
    assert.equal(during.request.prompt, 'Run checks')
    assert.equal(during.request.cwd, '/repo')
    assert.equal(during.request.model, 'o3')
    assert.throws(() => {
      ;(during.request as { target_node: string }).target_node = 'node-c'
    })
  }

  // Concurrent double submit is rejected while in flight.
  const duplicateDuringFlight = await store.submit(scope, gen1.connection, input)
  assert.equal(duplicateDuringFlight.outcome, 'busy')
  assert.equal(rpcCalls.length, 1)

  // Connection generation changes AFTER target accepted the work.
  gen1.invalidate()
  const gen2Calls: Array<{ method: string; params: Record<string, unknown> }> = []
  const gen2 = makeConnection('net-1', 2, async (method, params) => {
    gen2Calls.push({ method, params })
    if (method === 'ticket_list') {
      return {
        tickets: [
          makeTicket({
            call_ref: 'ref-1',
            target_node: 'node-b',
            title: 'Deploy check',
          }),
        ],
      }
    }
    throw new Error(`unexpected rpc: ${method}`)
  })

  store.syncConnection(gen2.connection)

  // Busy state revoked immediately; frozen request retained; never auto-sends.
  const afterDrop = store.getEntry(scope)
  assert.equal(afterDrop.kind, 'uncertain')
  assert.equal(isTicketSubmissionBusy(afterDrop), false)
  assert.equal(isTicketSubmissionGuarded(afterDrop), true)
  assert.equal(canExplicitReconcile(afterDrop, gen2.connection), true)
  assert.equal(canManualResubmit(afterDrop, gen2.connection), false)
  assert.equal(gen2Calls.length, 0)
  if (afterDrop.kind === 'uncertain') {
    assert.equal(afterDrop.phase, 'needs_reconcile')
    assert.equal(afterDrop.reason, 'interrupted')
    assert.equal(afterDrop.request.call_ref, 'ref-1')
    assert.equal(afterDrop.request.target_node, 'node-b')
  }

  // Manual resubmit is blocked before explicit safe read.
  const blocked = await store.submit(scope, gen2.connection, {
    ...input,
    target_node: 'node-other',
  })
  assert.equal(blocked.outcome, 'blocked')
  assert.equal(gen2Calls.length, 0)

  // Late rejection from gen1 does not wipe or alter the guarded entry.
  createCall.reject(new Error('设备连接已切换。原操作结果需要确认，不会自动重发。'))
  const gen1Result = await submitPromise
  assert.equal(gen1Result.outcome, 'interrupted')
  assert.equal(store.getEntry(scope).kind, 'uncertain')

  // Explicit safe read reconciles by call_ref + target_node and finds the accepted ticket without re-creating.
  const reconciled = await store.reconcile(scope, gen2.connection)
  assert.equal(reconciled.outcome, 'found')
  assert.deepEqual(gen2Calls, [
    {
      method: 'ticket_list',
      params: { target_node: 'node-b', call_ref: 'ref-1' },
    },
  ])
  assert.equal(store.getEntry(scope).kind, 'idle')
})

test('explicit reconcile requires matching both call_ref and target_node, and manual resubmit replays exact frozen request', async () => {
  let refCounter = 0
  const store = createTicketSubmissionStore({
    callRefFactory: () => `ref-${++refCounter}`,
  })
  const scope = ticketRetryScope('net-1', `tkt-${'1'.repeat(64)}`)
  const firstCall = deferred<TicketDetail>()

  const gen1 = makeConnection('net-1', 1, async () => firstCall.promise)
  const submit1 = store.submit(scope, gen1.connection, {
    title: 'Retry build',
    prompt: 'cargo test',
    cwd: '/repo',
    target_node: 'node-b',
    agent: 'codex',
  })

  // Interrupt connection.
  gen1.invalidate()
  const gen2Calls: Array<{ method: string; params: Record<string, unknown> }> = []
  let mismatch = true
  const gen2 = makeConnection('net-1', 2, async (method, params) => {
    gen2Calls.push({ method, params })
    if (method === 'ticket_list') {
      if (!mismatch) return { tickets: [] }
      // Same call_ref on a DIFFERENT target_node must NOT satisfy reconciliation for node-b.
      return {
        tickets: [
          makeTicket({
            call_ref: 'ref-1',
            target_node: 'node-wrong',
          }),
        ],
      }
    }
    if (method === 'ticket_create') {
      return makeTicket({
        ticket_id: `tkt-${'b'.repeat(64)}`,
        call_ref: String(params.call_ref),
        target_node: String(params.target_node),
        title: String(params.title),
      })
    }
    throw new Error(`unexpected ${method}`)
  })

  store.syncConnection(gen2.connection)
  firstCall.resolve(makeTicket({ call_ref: 'ref-1', target_node: 'node-b' }))
  assert.equal((await submit1).outcome, 'interrupted')

  assert.equal((await store.reconcile(scope, gen2.connection)).outcome, 'failed')
  assert.equal(canManualResubmit(store.getEntry(scope), gen2.connection), false)
  mismatch = false
  const rec = await store.reconcile(scope, gen2.connection)
  assert.equal(rec.outcome, 'not_found')

  const readyEntry = store.getEntry(scope)
  assert.equal(readyEntry.kind, 'uncertain')
  assert.equal(isTicketSubmissionGuarded(readyEntry), true)
  assert.equal(canManualResubmit(readyEntry, gen2.connection), true)
  if (readyEntry.kind === 'uncertain') {
    assert.equal(readyEntry.phase, 'ready_to_resubmit')
  }

  // Even if caller passes mutated fields/target, manual resubmit replays EXACT frozen target + call_ref.
  const resubmitted = await store.submit(scope, gen2.connection, {
    title: 'Mutated title',
    prompt: 'Mutated prompt',
    cwd: '/other',
    target_node: 'node-c',
    agent: 'claude',
  })
  assert.equal(resubmitted.outcome, 'created')
  assert.deepEqual(gen2Calls[2], {
    method: 'ticket_create',
    params: {
      title: 'Retry build',
      prompt: 'cargo test',
      cwd: '/repo',
      target_node: 'node-b',
      agent: 'codex',
      call_ref: 'ref-1',
    },
  })
  assert.equal(store.getEntry(scope).kind, 'idle')
})

test('connection change after reconcile demotes ready_to_resubmit back to needs_reconcile', async () => {
  let refCounter = 0
  const store = createTicketSubmissionStore({
    callRefFactory: () => `ref-${++refCounter}`,
  })
  const scope = ticketRetryScope('net-1', `tkt-${'2'.repeat(64)}`)

  const gen1 = makeConnection('net-1', 1, async () => {
    throw new Error('remote write outcome unknown; query ticket_get before retrying: peer not found')
  })
  const res1 = await store.submit(scope, gen1.connection, {
    title: 'Bot retry',
    prompt: 'run',
    cwd: '/repo',
    target_node: 'node-b',
    agent: 'codex',
  })
  assert.equal(res1.outcome, 'uncertain')

  const gen2 = makeConnection('net-1', 2, async (method) => {
    assert.equal(method, 'ticket_list')
    return { tickets: [] }
  })
  store.syncConnection(gen2.connection)
  assert.equal((await store.reconcile(scope, gen2.connection)).outcome, 'not_found')
  assert.equal(canManualResubmit(store.getEntry(scope), gen2.connection), true)

  // Another generation switch before clicking resubmit requires a fresh reconcile.
  gen2.invalidate()
  const gen3 = makeConnection('net-1', 3, async () => ({ tickets: [] }))
  store.syncConnection(gen3.connection)

  const afterGen3 = store.getEntry(scope)
  assert.equal(afterGen3.kind, 'uncertain')
  if (afterGen3.kind === 'uncertain') {
    assert.equal(afterGen3.phase, 'needs_reconcile')
  }
  assert.equal(canManualResubmit(afterGen3, gen3.connection), false)
  assert.equal((await store.submit(scope, gen3.connection, null)).outcome, 'blocked')
})

test('reconcile failure keeps manual resubmit blocked and revokes busy state', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'ref-fail-1' })
  const scope = createTicketScope('net-1')
  const gen1 = makeConnection('net-1', 1, async (method) => {
    if (method === 'ticket_create') throw new Error('timed out')
    throw new Error('temporary network error')
  })

  assert.equal(
    (
      await store.submit(scope, gen1.connection, {
        title: 'Build',
        prompt: 'build',
        cwd: '/repo',
        target_node: 'node-a',
        agent: 'codex',
      })
    ).outcome,
    'uncertain',
  )

  const rec = await store.reconcile(scope, gen1.connection)
  assert.equal(rec.outcome, 'failed')
  const entry = store.getEntry(scope)
  assert.equal(entry.kind, 'uncertain')
  assert.equal(isTicketSubmissionBusy(entry), false)
  assert.equal(canManualResubmit(entry, gen1.connection), false)
  assert.equal((await store.submit(scope, gen1.connection, null)).outcome, 'blocked')
})

test('isolates networks and tickets; late callbacks never wipe new network data; preserves across remount', async () => {
  let refCounter = 0
  const store = createTicketSubmissionStore({
    callRefFactory: () => `ref-${++refCounter}`,
  })

  const net1Create = createTicketScope('net-1')
  const net2Create = createTicketScope('net-2')
  const ticketA = ticketRetryScope('net-1', `tkt-${'a'.repeat(64)}`)
  const ticketB = ticketRetryScope('net-1', `tkt-${'b'.repeat(64)}`)
  const prop1 = ticketRetryScope('net-1', `tkt-${'a'.repeat(64)}`)
  const prop2 = ticketRetryScope('net-1', `tkt-${'b'.repeat(64)}`)

  const net1Pending = deferred<TicketDetail>()
  const net1Gen1 = makeConnection('net-1', 1, async () => net1Pending.promise)
  const net1Submit = store.submit(net1Create, net1Gen1.connection, {
    title: 'Net1 task',
    prompt: 'net1',
    cwd: '/net1',
    target_node: 'node-net1',
    agent: 'codex',
  })

  // Switch to net-2 before net-1 finishes.
  net1Gen1.invalidate()
  const net2Gen2 = makeConnection('net-2', 2, async (_method, params) =>
    makeTicket({
      ticket_id: `tkt-${'c'.repeat(64)}`,
      call_ref: String(params.call_ref),
      target_node: String(params.target_node),
      title: String(params.title),
    }),
  )
  store.syncConnection(net2Gen2.connection)

  // net-2 is completely clean and isolated.
  assert.equal(store.getEntry(net2Create).kind, 'idle')
  assert.equal(store.getEntry(ticketA).kind, 'idle')
  assert.equal(store.getEntry(ticketB).kind, 'idle')
  assert.equal(store.getEntry(prop1).kind, 'idle')
  assert.equal(store.getEntry(prop2).kind, 'idle')

  const net2Pending = deferred<TicketDetail>()
  const net2Slow = makeConnection('net-2', 2, async () => net2Pending.promise)
  const net2Submit = store.submit(net2Create, net2Slow.connection, {
    title: 'Net2 task',
    prompt: 'net2',
    cwd: '/net2',
    target_node: 'node-net2',
    agent: 'claude',
  })

  // Late settlement from net-1 must NOT disturb net-2's active submission or clear net-1's guard.
  net1Pending.resolve(makeTicket({ call_ref: 'ref-1', target_node: 'node-net1' }))
  assert.equal((await net1Submit).outcome, 'interrupted')

  assert.equal(store.getEntry(net2Create).kind, 'submitting')
  net2Pending.resolve(makeTicket({ call_ref: 'ref-2', target_node: 'node-net2', title: 'Net2 task' }))
  assert.equal((await net2Submit).outcome, 'created')
  assert.equal(store.getEntry(net2Create).kind, 'idle')

  // Simulate navigation/remount: unsubscribe all listeners, switch back to net-1.
  let notifications = 0
  const unsub = store.subscribe(() => {
    notifications += 1
  })
  unsub()

  const net1Gen3 = makeConnection('net-1', 3, async () => ({ tickets: [] }))
  store.syncConnection(net1Gen3.connection)

  // net-1's guarded submission survived network switch and unmount/remount!
  const restored = store.getEntry(net1Create)
  assert.equal(restored.kind, 'uncertain')
  if (restored.kind === 'uncertain') {
    assert.equal(restored.request.call_ref, 'ref-1')
    assert.equal(restored.request.target_node, 'node-net1')
    assert.equal(restored.phase, 'needs_reconcile')
  }
  assert.equal(notifications, 0)
})

test('future manual reissue of a successfully finished ticket uses a fresh call_ref and allows new overrides', async () => {
  let refCounter = 0
  const store = createTicketSubmissionStore({
    callRefFactory: () => `ref-${++refCounter}`,
  })
  const scope = ticketRetryScope('net-1', `tkt-${'f'.repeat(64)}`)
  const sentRefs: string[] = []
  const sentTargets: string[] = []
  const conn = makeConnection('net-1', 1, async (_method, params) => {
    sentRefs.push(String(params.call_ref))
    sentTargets.push(String(params.target_node))
    return makeTicket({
      ticket_id: `tkt-${String(sentRefs.length).repeat(64)}`,
      call_ref: String(params.call_ref),
      target_node: String(params.target_node),
    })
  })

  const first = await store.submit(scope, conn.connection, {
    title: 'Finished task',
    prompt: 'run once',
    cwd: '/repo',
    target_node: 'node-a',
    agent: 'codex',
  })
  assert.equal(first.outcome, 'created')
  assert.equal(store.getEntry(scope).kind, 'idle')

  const second = await store.submit(scope, conn.connection, {
    title: 'Finished task (rerun)',
    prompt: 'run again',
    cwd: '/repo',
    target_node: 'node-b',
    agent: 'claude',
  })
  assert.equal(second.outcome, 'created')
  assert.equal(store.getEntry(scope).kind, 'idle')
  assert.deepEqual(sentRefs, ['ref-1', 'ref-2'])
  assert.deepEqual(sentTargets, ['node-a', 'node-b'])
})

test('an unanswered retry stays locked when moving between chat and the same ticket detail', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'one-retry' })
  const sourceId = `tkt-${'b'.repeat(64)}`
  const fromChat = ticketRetryScope('net-1', sourceId)
  const fromDetail = ticketRetryScope('net-1', sourceId)
  const sent: unknown[] = []
  const connection = makeConnection('net-1', 1, async (method, params) => {
    if (method === 'ticket_list') {
      assert.deepEqual(params, { target_node: 'node-b', call_ref: 'one-retry' })
      return { tickets: [makeTicket({ call_ref: 'one-retry' })] }
    }
    sent.push(params)
    throw Object.assign(new Error('设备还没确认结果。先确认原操作的结果，别重复提交。'), {
      code: 'outcome_unknown',
    })
  }).connection
  const input = { title: 'Build', prompt: 'compile', cwd: '/repo', target_node: 'node-b', agent: 'codex' }
  assert.equal((await store.submit(fromChat, connection, input)).outcome, 'uncertain')
  assert.equal((await store.submit(fromDetail, connection, input)).outcome, 'blocked')
  assert.equal((await store.reconcile(fromDetail, connection)).outcome, 'found')
  assert.equal(store.getEntry(fromChat).kind, 'idle')
  assert.equal(sent.length, 1)
  assert.ok(isUncertainTicketWriteError(Object.assign(new Error('not found'), { code: 'outcome_unknown' })))
})

test('definite rejection clears guard while unknown-outcome errors keep guard', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'ref-def-1' })
  const scope = createTicketScope('net-1')
  const conn = makeConnection('net-1', 1, async () => {
    throw new Error('invalid ticket title')
  })

  const res = await store.submit(scope, conn.connection, {
    title: 'Bad',
    prompt: 'p',
    cwd: '/repo',
    target_node: 'node-a',
    agent: 'codex',
  })
  assert.deepEqual(res, { outcome: 'rejected', error: '工单创建失败。' })
  assert.equal(store.getEntry(scope).kind, 'idle')

  assert.equal(
    isUncertainTicketWriteError(
      new Error('remote write outcome unknown; query ticket_get before retrying: peer not found'),
    ),
    true,
  )
  assert.equal(isUncertainTicketWriteError(new Error('invalid ticket title')), false)
})

test('freezeTicketRequest validates boundaries', () => {
  assert.throws(
    () =>
      freezeTicketRequest({
        title: 'T',
        prompt: 'P',
        cwd: '/repo',
        target_node: '',
        agent: 'codex',
      }),
    /目标节点/,
  )
  assert.throws(
    () =>
      freezeTicketRequest({
        title: 'T',
        prompt: 'P',
        cwd: '/repo',
        target_node: 'node-a',
        agent: 'codex',
        call_ref: 'bad:ref',
      }),
    /请求编号/,
  )

})

test('interrupted reconcile revokes busy state and ignores late ticket_list settlement', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'ref-rec-int' })
  const scope = createTicketScope('net-1')

  const gen1 = makeConnection('net-1', 1, async () => {
    throw new Error('timed out')
  })
  assert.equal(
    (
      await store.submit(scope, gen1.connection, {
        title: 'Task',
        prompt: 'Do work',
        cwd: '/repo',
        target_node: 'node-a',
        agent: 'codex',
      })
    ).outcome,
    'uncertain',
  )

  const listDeferred = deferred<{ tickets: TicketSummary[] }>()
  const gen2 = makeConnection('net-1', 2, async () => listDeferred.promise)
  store.syncConnection(gen2.connection)

  const reconcilePromise = store.reconcile(scope, gen2.connection)
  assert.equal(isTicketSubmissionBusy(store.getEntry(scope)), true)
  // Concurrent reconcile is ignored while already reconciling.
  assert.equal((await store.reconcile(scope, gen2.connection)).outcome, 'noop')

  // Generation changes mid-reconcile.
  gen2.invalidate()
  const gen3 = makeConnection('net-1', 3, async () => ({ tickets: [] }))
  store.syncConnection(gen3.connection)

  const afterInterrupt = store.getEntry(scope)
  assert.equal(afterInterrupt.kind, 'uncertain')
  assert.equal(isTicketSubmissionBusy(afterInterrupt), false)
  assert.equal(canManualResubmit(afterInterrupt, gen3.connection), false)

  // Late reconcile response must NOT promote gen3 entry to ready_to_resubmit or clear it.
  listDeferred.resolve({ tickets: [makeTicket({ call_ref: 'ref-rec-int', target_node: 'node-a' })] })
  assert.equal((await reconcilePromise).outcome, 'interrupted')
  const stillGuarded = store.getEntry(scope)
  assert.equal(stillGuarded.kind, 'uncertain')
  if (stillGuarded.kind === 'uncertain') {
    assert.equal(stillGuarded.phase, 'needs_reconcile')
    assert.equal(stillGuarded.request.call_ref, 'ref-rec-int')
    assert.equal(stillGuarded.request.target_node, 'node-a')
  }
})

test('disconnect revokes busy state while offline and consecutive resubmit interruptions preserve original call_ref and target', async () => {
  let refs = 0
  const store = createTicketSubmissionStore({ callRefFactory: () => `ref-seq-${++refs}` })
  const scope = ticketRetryScope('net-1', `tkt-${'9'.repeat(64)}`)

  const attempt1 = deferred<TicketDetail>()
  const gen1 = makeConnection('net-1', 1, async () => attempt1.promise)
  const p1 = store.submit(scope, gen1.connection, {
    title: 'Bot rerun',
    prompt: 'run',
    cwd: '/repo',
    target_node: 'node-x',
    agent: 'codex',
  })

  // Offline drop (connection becomes null).
  gen1.invalidate()
  store.syncConnection(null)
  const offlineEntry = store.getEntry(scope)
  assert.equal(offlineEntry.kind, 'uncertain')
  assert.equal(isTicketSubmissionBusy(offlineEntry), false)
  assert.equal(canExplicitReconcile(offlineEntry, null), false)
  assert.equal(canManualResubmit(offlineEntry, null), false)

  // Reconnect on gen2, reconcile -> not_found, resubmit -> interrupted again!
  const attempt2 = deferred<TicketDetail>()
  const gen2 = makeConnection('net-1', 2, async (method) => {
    if (method === 'ticket_list') return { tickets: [] }
    return attempt2.promise
  })
  store.syncConnection(gen2.connection)
  assert.equal((await store.reconcile(scope, gen2.connection)).outcome, 'not_found')

  const p2 = store.submit(scope, gen2.connection, null)
  assert.equal(store.getEntry(scope).kind, 'submitting')

  gen2.invalidate()
  const gen3 = makeConnection('net-1', 3, async () => ({
    tickets: [makeTicket({ call_ref: 'ref-seq-1', target_node: 'node-x' })],
  }))
  store.syncConnection(gen3.connection)

  attempt1.reject(new Error('dropped'))
  attempt2.reject(new Error('dropped'))
  assert.equal((await p1).outcome, 'interrupted')
  assert.equal((await p2).outcome, 'interrupted')

  const afterDoubleInterrupt = store.getEntry(scope)
  assert.equal(afterDoubleInterrupt.kind, 'uncertain')
  if (afterDoubleInterrupt.kind === 'uncertain') {
    assert.equal(afterDoubleInterrupt.phase, 'needs_reconcile')
    assert.equal(afterDoubleInterrupt.request.call_ref, 'ref-seq-1')
    assert.equal(afterDoubleInterrupt.request.target_node, 'node-x')
  }
  assert.equal(refs, 1)

  // Final explicit reconcile finds it by original call_ref + target_node.
  const finalReconcile = await store.reconcile(scope, gen3.connection)
  assert.equal(finalReconcile.outcome, 'found')
  assert.equal(store.getEntry(scope).kind, 'idle')
})

test('a slow retry detail read reserves the source ticket before either screen can dispatch', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'single-retry' })
  const id = 'tkt-' + 'a'.repeat(64)
  const fromChat = ticketRetryScope('network', id)
  const fromDetail = ticketRetryScope('network', id)
  const input = { title: 'Build', prompt: 'compile', cwd: '/repo', target_node: 'node-b', agent: 'codex' }
  const loading = deferred<typeof input>()
  let writes = 0
  const { connection } = makeConnection('network', 7, async (method, params) => {
    assert.equal(method, 'ticket_create')
    writes++
    return makeTicket({ call_ref: String(params.call_ref) })
  })
  const first = store.submit(fromChat, connection, () => loading.promise)
  assert.equal(store.getEntry(fromDetail).kind, 'preparing')
  assert.equal((await store.submit(fromDetail, connection, input)).outcome, 'busy')
  assert.equal(writes, 0)
  loading.resolve(input)
  assert.equal((await first).outcome, 'created')
  assert.equal(writes, 1)
  assert.equal(store.getEntry(fromDetail).kind, 'idle')
})

test('an interrupted detail read cannot dispatch after another connection completes the retry', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'new' })
  const scope = ticketRetryScope('network', 'tkt-' + 'b'.repeat(64))
  const input = { title: 'Build', prompt: 'compile', cwd: '/repo', target_node: 'node-b', agent: 'codex' }
  const loading = deferred<typeof input>()
  let writes = 0
  const send = async () => { ++writes; return makeTicket({ call_ref: 'new' }) }
  const first = makeConnection('network', 1, send)
  const old = store.submit(scope, first.connection, () => loading.promise)
  first.invalidate()
  const next = makeConnection('network', 2, send)
  store.syncConnection(next.connection)
  assert.equal(store.getEntry(scope).kind, 'idle')
  assert.equal((await store.submit(scope, next.connection, input)).outcome, 'created')
  loading.resolve(input)
  assert.equal((await old).outcome, 'interrupted')
  assert.equal(writes, 1)
})

test('explicit remote rejection releases the prior request for correction', async () => {
  const error = Object.assign(new Error('outside allowed network root'), { responded: true })
  const store = createTicketSubmissionStore({ callRefFactory: () => 'correctable' })
  const scope = createTicketScope('network')
  const input = { title: 'Build', prompt: 'compile', cwd: '/other', target_node: 'node-b', agent: 'codex' }
  const { connection } = makeConnection('network', 1, async (_, params) => {
    if (params.cwd === '/other') throw error
    return makeTicket({ call_ref: 'correctable' })
  })
  assert.equal((await store.submit(scope, connection, input)).outcome, 'rejected')
  assert.equal(store.getEntry(scope).kind, 'idle')
  assert.equal((await store.submit(scope, connection, { ...input, cwd: '/repo' })).outcome, 'created')
})

test('an uncertain remote dispatch asks for a receipt, not a new invitation', async () => {
  const store = createTicketSubmissionStore({ callRefFactory: () => 'ref-1' })
  const scope = createTicketScope('net-1')
  const calls: string[] = []
  const { connection } = makeConnection('net-1', 1, async method => {
    calls.push(method)
    if (method === 'ticket_create') throw new Error('remote write outcome unknown; query ticket_get before retrying')
    return { tickets: [makeTicket()] }
  })
  const result = await store.submit(scope, connection, {
    title: 'Run tests', prompt: 'pnpm test', cwd: '/repo', target_node: 'node-b', agent: 'codex',
  })
  assert.equal(result.outcome, 'uncertain')
  assert.match(result.message, /工单/)
  assert.doesNotMatch(result.message, /加入链接/)
  assert.equal((await store.reconcile(scope, connection)).outcome, 'found')
  assert.deepEqual(calls, ['ticket_create', 'ticket_list'])
})

test('ticket leftover copy stays on ticketCopy', () => {
  assert.equal(ticketCopy.offlineSubmit, '当前离线，连上设备后再派发。')
  assert.equal(ticketCopy.needReconcile, '请先刷新状态，查看工单是否已创建。')
  assert.equal(ticketCopy.notFoundResubmit, '暂时没看到这张工单。重试会沿用原来的内容、目标节点和编号。')
  assert.equal(ticketCopy.unseenWillReuse, '暂时没看到这张工单，重试时会沿用原来的内容、目标节点和编号。')
  assert.notEqual(ticketCopy.unseenWillReuse, ticketCopy.notFoundResubmit)
  assert.notEqual(ticketCopy.createLocked, ticketCopy.retryLocked)
  assert.notEqual(ticketCopy.pickAgent, '请选择执行代理。')
  assert.deepEqual(ticketFilterOptions.map((item) => item.value), ['all', 'open', 'finished', 'cancelled'])
})

test('ticket select options share one placeholder and keep unknown nodes selectable', () => {
  assert.deepEqual(ticketAgentSelectOptions('codex').map((item) => item.value), ['codex', 'claude', 'antigravity'])
  assert.equal(ticketAgentSelectOptions('').some((item) => item.value === UNSET_TICKET_AGENT), true)
  assert.equal(ticketAgentSelectOptions('other')[0]?.label, '无效代理（other），请重新选择')
  const nodes = [
    { device_id: 'node-a', name: '工作室', online: true, local: false, revoked: false, max_seq: 0, head_hash: '' },
    { device_id: 'gone', name: '旧设备', online: false, local: false, revoked: true, max_seq: 0, head_hash: '' },
  ]
  assert.equal(ticketNodeSelectOptions(nodes, '')[0]?.value, UNSET_TICKET_NODE)
  assert.equal(ticketNodeSelectOptions(nodes, 'node-a').some((item) => item.label === '工作室（在线）'), true)
  assert.equal(ticketNodeSelectOptions(nodes, 'gone').at(-1)?.label, '旧设备（已移除，请改选）')
  assert.equal(ticketNodeSelectOptions(nodes, 'missing-node-id').at(-1)?.label, 'missing-node…（未在当前节点列表）')
})

test('web and mobile ticket screens do not rewrite leftover submission copy', () => {
  const files = [
    '../../../apps/app/src/routes/_app/tickets.index.tsx',
    '../../../apps/app/src/routes/_app/tickets.$ticketId.tsx',
    '../../../apps/app/src/features/bots/proposal-card.tsx',
    '../../../apps/app/src/features/bots/bot-form.tsx',
    '../../../apps/mobile/app/tickets.tsx',
    '../../../apps/mobile/app/ticket/[ticketId].tsx',
    '../../../apps/mobile/src/features/bots/proposal-card.tsx',
    '../../../apps/mobile/src/features/bots/bot-form.tsx',
  ]
  const banned = [
    ticketCopy.offlineSubmit,
    ticketCopy.needReconcile,
    ticketCopy.unseenWillReuse,
    ticketCopy.createLocked,
    ticketCopy.retryLocked,
    ticketCopy.lockedNeedRefresh,
    ticketCopy.dispatching,
    ticketCopy.retryDispatch,
    ticketCopy.confirmRetry,
    ticketCopy.createAndDispatch,
    ticketCopy.checking,
    ticketCopy.refreshStatus,
  ]
  for (const relative of files) {
    const source = readFileSync(new URL(relative, import.meta.url), 'utf8')
    for (const text of banned) {
      assert.equal(source.includes(`'${text}'`) || source.includes(`"${text}"`), false, `${relative} still hardcodes ${text}`)
    }
  }
})

test('an unreachable target node is explained for creation and retry', async () => {
  const unreachable = '无法连接目标节点，工单未创建。请确认该节点在线后重试。'
  const store = createTicketSubmissionStore({ callRefFactory: () => 'ref-away-1' })
  const scope = createTicketScope('net-1')
  const conn = makeConnection('net-1', 1, async () => {
    throw Object.assign(new Error(unreachable), { responded: true })
  })
  const input = { title: 'Build', prompt: 'p', cwd: '/repo', target_node: 'node-b', agent: 'codex' }
  assert.deepEqual(await store.submit(scope, conn.connection, input), { outcome: 'rejected', error: unreachable })
  assert.deepEqual(
    await store.submit(scope, conn.connection, input, { actionLabel: '重试工单' }),
    { outcome: 'rejected', error: unreachable },
  )
  assert.equal(store.getEntry(scope).kind, 'idle')
})
