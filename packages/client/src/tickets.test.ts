import assert from 'node:assert/strict'
import test from 'node:test'
import { TICKET_SYNC_GRACE_MS, awaitTicket, expectTicketSync, cancelTicket, createTicket, getTicket, getTicketLogs, listTickets, validateTicketId } from './tickets.ts'
import { sendAssistantMessage, DEFAULT_ASSISTANT_CONFIG } from './assistant-chat.ts'

const validId = `tkt-${'a'.repeat(64)}`

test('validateTicketId enforces tkt- + 64 lowercase hex', () => {
  assert.equal(validateTicketId(validId), true)
  assert.equal(validateTicketId('tkt-short'), false)
  assert.equal(validateTicketId(`tkt-${'A'.repeat(64)}`), false)
})

test('ticket helpers call clean RPC methods without conversation_id', async () => {
  const calls: Array<{ method: string; params: Record<string, unknown> }> = []
  const rpc = async (method: string, params: Record<string, unknown>) => {
    calls.push({ method, params })
    if (method === 'ticket_list') return { tickets: [] }
    return { ticket_id: validId, lines: [] }
  }
  await listTickets(rpc, { state: 'open', limit: 10 })
  await createTicket(rpc, { title: 'Test', prompt: 'Run', cwd: '/tmp' })
  await getTicket(rpc, validId)
  await cancelTicket(rpc, validId, 'done')
  await getTicketLogs(rpc, validId, { tail: true })
  assert.deepEqual(
    calls.map((c) => c.method),
    ['ticket_list', 'ticket_create', 'ticket_get', 'ticket_cancel', 'ticket_logs'],
  )
  assert.equal('conversation_id' in calls[1].params, false)
})

test('stateless node_agent assistant calls node_chat RPC', async () => {
  let calledMethod = ''
  const text = await sendAssistantMessage(
    DEFAULT_ASSISTANT_CONFIG,
    [{ role: 'user', content: 'hi' }],
    async (method) => {
      calledMethod = method
      return { text: 'hello back', agent: 'codex', target_node: 'n1' }
    },
  )
  assert.equal(calledMethod, 'node_chat')
  assert.equal(text, 'hello back')
})

test('direct Bot chat rejects unsafe endpoints and never retries a refused request', async (t) => {
  const request = t.mock.method(globalThis, 'fetch', async (_url: string, init: RequestInit) => {
    assert.equal(init.redirect, 'error')
    assert.equal(init.credentials, 'omit')
    assert.ok(init.signal)
    assert.deepEqual(JSON.parse(String(init.body)), { model: 'selected', messages })
    return new Response(null, { status: 429 })
  })
  const messages = [{ role: 'user' as const, content: 'hello' }]
  const config = { ...DEFAULT_ASSISTANT_CONFIG, mode: 'local_api_key' as const, apiKey: 'fixture', apiModel: 'selected' }
  for (const url of ['http://example.invalid', 'https://user@example.invalid', 'https://example.invalid/?q=1']) {
    await assert.rejects(sendAssistantMessage({ ...config, apiBaseUrl: url }, messages))
  }
  assert.equal(request.mock.callCount(), 0)
  await assert.rejects(sendAssistantMessage(config, messages), /429/)
  assert.equal(request.mock.callCount(), 1)
})

test('awaitTicket waits only for a just-dispatched ticket that has not synced, within its deadline', async (t) => {
  const id = `tkt-${'b'.repeat(64)}`
  let reads = 0, waits = 0
  const lagging = async () => {
    if (++reads < 3) throw new Error('ticket not found')
    return { ticket_id: id }
  }
  const wait = { current: () => true, onWait: () => { waits++ }, intervalMs: 0 }
  await assert.rejects(awaitTicket(lagging, id, wait), /ticket not found/)
  assert.equal(waits, 0, 'an unknown ticket fails at once')
  await createTicket(async () => ({ ticket_id: id }), { title: 'Test', prompt: 'Run', cwd: '/tmp' })
  reads = 0
  await assert.rejects(awaitTicket(lagging, id, { ...wait, current: () => false }), /ticket not found/)
  await assert.rejects(awaitTicket(async () => { throw new Error('connection closed') }, id, wait), /closed/)
  assert.equal(waits, 0)
  reads = 0
  assert.equal((await awaitTicket(lagging, id, wait)).ticket_id, id)
  assert.equal(waits, 2)
  reads = 0
  await assert.rejects(awaitTicket(lagging, id, wait), /ticket not found/)
  assert.equal(waits, 2, 'a synced ticket is no longer awaited')
  t.mock.timers.enable({ apis: ['Date'], now: 1_000_000 })
  expectTicketSync(id)
  t.mock.timers.tick(TICKET_SYNC_GRACE_MS)
  reads = 0
  await assert.rejects(awaitTicket(lagging, id, wait), /ticket not found/)
  assert.equal(waits, 2)
})
