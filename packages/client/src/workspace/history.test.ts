import assert from 'node:assert/strict'
import test from 'node:test'
import { completeHistory } from './history-fixture.ts'
import { cancelHistoryLabel, HistoryRequests, loadMoreHistoryLabel, mergeConversationSnapshot, mergeHistoryPage, readConversationHistory } from './history.ts'
import { historySections, parseConversation, parseHistoryPage, parseRecords } from './model.ts'
import { conversationSectionLimit, mergeConversation } from './records.ts'
import type { HistoryPage, HistorySection } from './types.ts'

const message = (id: string, rank: number, text = id) => ({ message_id: id, rank: String(rank).padStart(20, '0'), role: 'user', text, event_hash: id, created_at_ms: rank })
const snapshot = (extra: Record<string, unknown> = {}) => parseConversation({
  conversation: { conversation_id: 'chat', owner: 'owner', owner_epoch: 1, title: '' }, history_authority: 'authority', history: completeHistory(),
  messages: [message('newest', 10)], works: [], deliveries: [], checks: [], local_node: 'entry', changes: [], overwritten: [],
  scheduler: { jobs: [], scope_jobs: [], unanswered: [] },
  bot_settings: { skills: [], schedules: [], memory: [], memory_conflicts: [], memory_sync_conflicts: { items: [], has_more: false } },
  sent: [], sent_coverage: { scope: 'main', omitted: 0 }, questions: [], sessions: [], ...extra,
}, 'chat')
const rawPage = (section: HistorySection, items: unknown[], next_cursor: string | null = null) => ({ conversation_id: 'chat', history_authority: 'authority', section, items, next_cursor, complete: next_cursor === null })
const page = (section: HistorySection, items: unknown[], cursor: string | null = null) => parseHistoryPage(rawPage(section, items, cursor), 'chat', section)
const bounded = () => snapshot({ history: { ...completeHistory(), messages: { next_cursor: 'before-newest', complete: false } } })

// A literal inventory catches a missing parser/control whenever the final protocol changes.
test('every snapshot section requires typed coverage and has a typed page parser', () => {
  assert.deepEqual(historySections, ['messages', 'works', 'changes', 'questions', 'sessions', 'jobs', 'scope_jobs', 'owner_jobs', 'owner_scope_jobs', 'owner_memory_conflicts', 'checks', 'deliveries', 'unanswered', 'skills', 'schedules', 'memory', 'memory_conflicts', 'memory_sync_conflicts', 'overwritten'])
  for (const section of historySections) {
    assert.equal(page(section, []).section, section)
    assert.throws(() => snapshot({ history: { ...completeHistory(), [section]: undefined } }))
  }
  assert.throws(() => snapshot({ history: { ...completeHistory(), invented: { next_cursor: null, complete: true } } }))
  assert.throws(() => snapshot({ history_authority: undefined }))
  assert.throws(() => page('messages', [{ message_id: 'missing-fields' }]))
  assert.throws(() => parseHistoryPage(rawPage('messages', []), 'other', 'messages'))
  assert.throws(() => parseHistoryPage(rawPage('messages', []), 'chat', 'works'))
  assert.throws(() => parseHistoryPage({ ...rawPage('messages', []), complete: false }, 'chat', 'messages'))
})

test('older pages merge in shared order, deduplicate stable IDs and cannot overwrite newer pushes', () => {
  const initial = bounded()
  const changed = mergeConversation(initial, parseRecords({ conversation_id: 'chat', history_authority: 'authority', refresh_metadata: true, messages: [message('newest', 10, 'pushed update')], works: [] }))
  const loaded = mergeHistoryPage(changed, page('messages', [message('old', 1), message('newest', 10, 'stale')], 'older'))
  assert.deepEqual(loaded.messages.map((item) => [item.message_id, item.text]), [['old', 'old'], ['newest', 'pushed update']])
  const repeated = mergeHistoryPage(loaded, page('messages', [message('old', 1), message('older', 0)]))
  assert.deepEqual(repeated.messages.map((item) => item.message_id), ['older', 'old', 'newest'])
  assert.equal(repeated.history.messages.complete, true)
  assert.throws(() => mergeHistoryPage(loaded, { ...page('messages', []), history_authority: 'fork' }))
})

test('refresh preserves loaded rows and cursor while protecting pushes that arrived during its read', () => {
  const initial = bounded()
  const loaded = mergeHistoryPage(initial, page('messages', [message('old', 1)], 'older'))
  const pushed = mergeConversation(loaded, parseRecords({ conversation_id: 'chat', history_authority: 'authority', refresh_metadata: true, messages: [message('newest', 10, 'changed after refresh began'), message('live', 11)], works: [] }))
  const refreshed = mergeConversationSnapshot(pushed, bounded(), loaded)
  assert.deepEqual(refreshed.messages.map((item) => [item.message_id, item.text]), [['old', 'old'], ['newest', 'changed after refresh began'], ['live', 'live']])
  assert.equal(refreshed.history.messages.next_cursor, 'older')
  const fork = snapshot({ history_authority: 'fork', messages: [message('fork-only', 2)] })
  assert.deepEqual(mergeConversationSnapshot(refreshed, fork, refreshed).messages.map((item) => item.message_id), ['fork-only'])
})

test('a disjoint refreshed window exposes its gap instead of claiming the loaded history is complete', () => {
  const initial = snapshot({ messages: [message('old', 1)] })
  const refreshed = mergeConversationSnapshot(initial, bounded(), initial)
  assert.deepEqual(refreshed.messages.map((item) => item.message_id), ['old', 'newest'])
  assert.equal(refreshed.history.messages.next_cursor, 'before-newest')
})

test('sessions keep separate devices, and conflict records keep duplicate occurrences by history_id', () => {
  const session = { node: 'node-a', agent: 'codex', session_id: 'session', cwd: '/', summary: '', muted: false, created_at_ms: 1, rank: 'rank' }
  const conflict = { history_id: 'conflict-a', call_ref: 'remember', memory_id: 'memory', expected_epoch: 1, actual_epoch: 1, expected_revision: '', actual_revision: '', reason: 'changed' }
  let loaded = mergeHistoryPage(snapshot(), page('sessions', [session, { ...session, node: 'node-b' }]))
  loaded = mergeHistoryPage(loaded, page('memory_conflicts', [conflict, { ...conflict, history_id: 'conflict-b' }]))
  loaded = mergeHistoryPage(loaded, page('memory_conflicts', [conflict]))
  assert.deepEqual(loaded.sessions.map((item) => item.node), ['node-a', 'node-b'])
  assert.deepEqual(loaded.bot_settings.memory_conflicts?.map((item) => item.history_id), ['conflict-a', 'conflict-b'])
  assert.throws(() => page('memory_conflicts', [{ ...conflict, history_id: undefined }]))
})

test('one explicit read advances empty incomplete pages and stops on a visible page without fetching all history', async () => {
  const calls: Record<string, unknown>[] = [], received: HistoryPage[] = []
  const replies = [rawPage('messages', [], 'second'), rawPage('messages', [], 'third'), rawPage('messages', [message('old', 1)], 'fourth')]
  await readConversationHistory({ conversationId: 'chat', section: 'messages', cursor: 'first', authority: 'authority', current: () => true, apply: (value) => received.push(value), rpc: async (method, params) => {
    assert.equal(method, 'conversation_history'); calls.push(params)
    const reply = replies.shift(); assert.ok(reply); return reply
  } })
  assert.deepEqual(calls, ['first', 'second', 'third'].map((cursor) => ({ conversation_id: 'chat', section: 'messages', cursor, limit: 50 })))
  assert.deepEqual(received.map((item) => item.next_cursor), ['second', 'third', 'fourth'])
})

test('history reads reject cursor cycles before applying the repeated page or fetching again', async () => {
  for (const fixture of [
    { cursor: 'A', requested: ['A', 'B'], applied: ['B'], replies: [rawPage('messages', [], 'B'), rawPage('messages', [], 'A')] },
    { cursor: null, requested: [null, 'A', 'B'], applied: ['A', 'B'], replies: [rawPage('messages', [], 'A'), rawPage('messages', [], 'B'), rawPage('messages', [], 'A')] },
    { cursor: 'A', requested: ['A', 'B'], applied: ['B'], replies: [rawPage('messages', [], 'B'), rawPage('messages', [message('old', 1)], 'A')] },
  ]) {
    const requested: unknown[] = [], received: HistoryPage[] = []
    await assert.rejects(readConversationHistory({ conversationId: 'chat', section: 'messages', cursor: fixture.cursor, authority: 'authority', current: () => true, apply: (value) => received.push(value), rpc: async (_method, params) => {
      requested.push(params.cursor)
      const reply = fixture.replies.shift()
      if (!reply) throw new Error('controlled RPC sentinel: cursor cycle was not rejected')
      return reply
    } }), { message: '历史分页没有前进，请重新读取对话。' })
    assert.deepEqual(requested, fixture.requested)
    assert.deepEqual(received.map((item) => item.next_cursor), fixture.applied)
    assert.equal(received.at(-1)?.complete, false)
  }
})

test('history reads preserve long finite empty scans and stop at a visible or terminal page', async () => {
  for (const terminal of [false, true]) {
    const cursor = terminal ? null : 'first'
    let calls = 0, shown = bounded()
    await readConversationHistory({ conversationId: 'chat', section: 'messages', cursor, authority: 'authority', current: () => true, apply: (value) => { shown = mergeHistoryPage(shown, value) }, rpc: async (_method, params) => {
      assert.equal(params.cursor, calls === 0 ? cursor : `empty-${calls}`)
      calls++
      if (calls <= 2048) return rawPage('messages', [], `empty-${calls}`)
      assert.equal(calls, 2049, 'read continued past a visible or terminal page')
      return terminal ? rawPage('messages', []) : rawPage('messages', [message('old', 1)], 'older-visible')
    } })
    assert.equal(calls, 2049)
    assert.deepEqual(shown.messages.map((item) => item.message_id), terminal ? ['newest'] : ['old', 'newest'])
    assert.deepEqual(shown.history.messages, terminal ? { next_cursor: null, complete: true } : { next_cursor: 'older-visible', complete: false })
  }
})

test('cancelling an empty scan discards its late cyclic page and sends no next request', async () => {
  const requests = new HistoryRequests(), request = requests.start('messages'); assert.ok(request)
  const received: HistoryPage[] = [], requested: unknown[] = []
  let release: (value: unknown) => void = () => {}
  const result = readConversationHistory({ conversationId: 'chat', section: 'messages', cursor: 'A', authority: 'authority', current: request.current, apply: (value) => received.push(value), rpc: async (_method, params) => {
    requested.push(params.cursor)
    if (requested.length === 1) return rawPage('messages', [], 'B')
    assert.equal(requested.length, 2, 'cancelled scan sent another request')
    return new Promise((resolve) => { release = resolve })
  } })
  await new Promise<void>((resolve) => setImmediate(resolve))
  assert.deepEqual(requested, ['A', 'B'])
  requests.cancel('messages')
  release(rawPage('messages', [], 'A'))
  await result
  assert.deepEqual(requested, ['A', 'B'])
  assert.deepEqual(received.map((item) => item.next_cursor), ['B'])
  assert.equal(request.current(), false)
})

test('cancelled requests and prior connection visits cannot apply late results or erase newer requests', async () => {
  const requests = new HistoryRequests(), old = requests.start('messages'); assert.ok(old)
  assert.equal(requests.start('messages'), null)
  let release: (value: unknown) => void = () => {}, applied = 0
  const result = readConversationHistory({ conversationId: 'chat', section: 'messages', cursor: 'first', authority: 'authority', current: old.current, apply: () => { applied++ }, rpc: () => new Promise((resolve) => { release = resolve }) })
  requests.reset()
  const next = requests.start('messages'); assert.ok(next)
  release(rawPage('messages', [message('old', 1)])); await result
  old.finish()
  assert.equal(applied, 0)
  assert.equal(next.current(), true)
  requests.cancel('messages')
  assert.equal(next.current(), false)
})

test('history reads reject authority changes and nonadvancing cursors before applying a row', async () => {
  for (const reply of [{ ...rawPage('messages', []), history_authority: 'fork' }, rawPage('messages', [], 'first')]) {
    await assert.rejects(readConversationHistory({ conversationId: 'chat', section: 'messages', cursor: 'first', authority: 'authority', current: () => true, apply: () => assert.fail('invalid page applied'), rpc: async () => reply }))
  }
})

test('all nineteen sections retain their typed records through repeated pages', () => {
  const hash = 'a'.repeat(64), other = 'b'.repeat(64)
  const fixtures: Record<HistorySection, unknown> = {
    messages: message('messages', 1),
    works: { work_id: 'works', trigger: 't', target_node: 'entry', cwd: '/', title: '', prompt: '', summary: '', outcome: null, result_text: '', failure_reason: null, state: 'running', dispatcher: 'entry', call_ref: 'call', continues: null, parent: null, thread: null, phase: null, resolved: { provider: 'codex', model: null }, dispatched_at_ms: 0, finished_at_ms: null },
    changes: { change_id: 'changes', conversation_id: 'chat', cause: null, event_hash: 'change', created_at_ms: 1, change: { kind: 'profile', name: { before: 'old', after: 'new' } } },
    questions: { question_id: 'questions', conversation_id: 'chat', target: { kind: 'bot_main', bot_id: 'bot' }, bot: null, severity: 'info', text: '?', choices: [], about: { node: 'entry', agent: null, session_id: 'session', cwd: '/', summary: '' }, author: 'entry', created_at_ms: 1, answer: null, closed: null },
    sessions: { node: 'entry', agent: 'codex', session_id: 'sessions', cwd: '/', summary: '', muted: false, created_at_ms: 1 },
    jobs: { trigger: 'jobs', scope: { kind: 'main' }, state: 'queued', source_node: 'entry' },
    scope_jobs: { trigger: 'scope_jobs', conversation_id: 'chat', scope: { kind: 'main' }, state: 'queued', kind: 'human', lane: 'main', source_node: 'entry', sequence: 1, owner: 'owner', message_id: null, reply_message_id: 'reply' },
    owner_jobs: { trigger: 'owner_jobs', scope: { kind: 'main' }, state: 'queued', source_node: 'owner' },
    owner_scope_jobs: { trigger: 'owner_scope_jobs', conversation_id: 'chat', scope: { kind: 'main' }, state: 'queued', kind: 'human', lane: 'main', source_node: 'owner', sequence: 1, owner: 'owner', message_id: null, reply_message_id: 'reply' },
    owner_memory_conflicts: { history_id: 'owner_memory_conflicts', call_ref: 'call', memory_id: 'memory', expected_epoch: 1, actual_epoch: 1, expected_revision: '', actual_revision: '', reason: 'changed' },
    checks: { check_id: 'checks', conversation_id: 'chat', trigger: 't', attempt_id: 'a', detail: '', process_groups: [], created_at_ms: 1 },
    deliveries: { work_id: 'deliveries', target_node: 'entry', state: 'dispatch_waiting', cwd: '/' },
    unanswered: 'unanswered',
    skills: { skill_id: 'skills', name: 'Skill', description: '' },
    schedules: { schedule_id: 'schedules', name: 'Schedule', prompt: '', first_run_at_ms: 1, enabled: true, next_run_at_ms: null },
    memory: { memory_id: 'memory', text: '完整记忆', metadata: { epoch: 1, revision: hash, control_revision: 1, origin: 'user', user_controlled: true, essential: false, source_event_hash: other } },
    memory_conflicts: { history_id: 'memory_conflicts', call_ref: 'call', memory_id: 'memory', expected_epoch: 1, actual_epoch: 1, expected_revision: '', actual_revision: '', reason: 'changed' },
    memory_sync_conflicts: { memory_id: 'memory_sync_conflicts', losing_revision: hash, winning_revision: other, losing_event_hash: hash, winning_event_hash: other, reason: 'user_protected' },
    overwritten: { change_id: 'overwritten', by: 'entry', field: 'name', value: 'new' },
  }
  let loaded = snapshot({ messages: [], scheduler: { jobs: [], scope_jobs: [], unanswered: [], remote: { owner: 'owner', reachable: true, jobs: [], scope_jobs: [], memory_conflicts: [] } } })
  for (const section of historySections) {
    const parsed = page(section, [fixtures[section]])
    loaded = mergeHistoryPage(mergeHistoryPage(loaded, parsed), parsed)
  }
  assert.deepEqual(loaded.messages.map((item) => item.message_id), ['messages'])
  assert.deepEqual(loaded.works.map((item) => item.work_id), ['works', 'deliveries'])
  assert.deepEqual(loaded.changes.map((item) => item.change_id), ['changes'])
  assert.deepEqual(loaded.questions.map((item) => item.question_id), ['questions'])
  assert.deepEqual(loaded.sessions.map((item) => item.session_id), ['sessions'])
  assert.deepEqual(loaded.scheduler?.local_jobs.map((item) => item.trigger), ['jobs'])
  assert.deepEqual(loaded.scheduler?.scope_jobs.map((item) => item.trigger), ['scope_jobs'])
  assert.deepEqual(loaded.scheduler?.remote?.jobs.map((item) => item.trigger), ['owner_jobs'])
  assert.deepEqual(loaded.scheduler?.remote?.scope_jobs.map((item) => item.trigger), ['owner_scope_jobs'])
  assert.deepEqual(loaded.scheduler?.remote?.memory_conflicts?.map((item) => item.history_id), ['owner_memory_conflicts'])
  assert.deepEqual(loaded.checks.map((item) => item.check_id), ['checks'])
  assert.deepEqual(loaded.deliveries.map((item) => item.work_id), ['deliveries'])
  assert.deepEqual(loaded.scheduler?.unanswered, ['unanswered'])
  assert.deepEqual(loaded.bot_settings.skills.map((item) => item.skill_id), ['skills'])
  assert.deepEqual(loaded.bot_settings.schedules.map((item) => item.schedule_id), ['schedules'])
  assert.deepEqual(loaded.bot_settings.memory.map((item) => item.memory_id), ['memory'])
  assert.deepEqual(loaded.bot_settings.memory_conflicts?.map((item) => item.history_id), ['memory_conflicts'])
  assert.deepEqual(loaded.bot_settings.memory_sync_conflicts.items.map((item) => item.memory_id), ['memory_sync_conflicts'])
  assert.deepEqual(loaded.overwritten.map((item) => item.change_id), ['overwritten'])
  assert(historySections.every((section) => loaded.history[section].complete))
})

test('historical Works preserve server order and accepted rows replace pending delivery summaries once', () => {
  const initial = snapshot({ deliveries: [{ work_id: 'work', target_node: 'entry', state: 'dispatch_waiting', cwd: '/' }, { work_id: 'work', target_node: 'entry', state: 'stop_waiting' }] })
  const work = (work_id: string) => ({ work_id, trigger: 't', target_node: 'entry', cwd: '/', title: '', prompt: '', summary: '', outcome: null, result_text: '', failure_reason: null, state: 'running', dispatcher: 'entry', call_ref: 'call', continues: null, parent: null, thread: null, phase: null, resolved: { provider: 'codex', model: null }, dispatched_at_ms: 0, finished_at_ms: null })
  const loaded = mergeHistoryPage(initial, page('works', [work('old-z'), work('work')]))
  assert.deepEqual(loaded.works.map((item) => [item.work_id, item.state, item.stop]), [['old-z', 'running', undefined], ['work', 'running', 'stop_waiting']])
  assert.equal(loaded.deliveries.length, 2)
  const baseline = loaded
  const pushed = mergeConversation(loaded, parseRecords({ conversation_id: 'chat', history_authority: 'authority', refresh_metadata: true, messages: [message('pushed', 11)], works: [] }))
  assert.equal(pushed.works[0], baseline.works[0], 'an unrelated push preserves row identity for refresh fencing')
})

test('a pending local job gaining its reporting node updates once while owner observations stay separate', () => {
  const initial = snapshot({ history: { ...completeHistory(), jobs: { next_cursor: 'older', complete: false } }, scheduler: { jobs: [{ trigger: 'same', scope: { kind: 'main' }, state: 'pending_delivery' }], scope_jobs: [], unanswered: [] } })
  const incoming = snapshot({ history: { ...completeHistory(), jobs: { next_cursor: 'new-cursor', complete: false } }, scheduler: { jobs: [{ trigger: 'same', scope: { kind: 'main' }, state: 'running', source_node: 'entry' }], scope_jobs: [], unanswered: [], remote: { owner: 'owner', reachable: true, jobs: [{ trigger: 'same', scope: { kind: 'main' }, state: 'completed', source_node: 'owner' }], scope_jobs: [], memory_conflicts: [] } } })
  const refreshed = mergeConversationSnapshot(initial, incoming, initial)
  assert.deepEqual(refreshed.scheduler?.local_jobs.map((job) => [job.trigger, job.state]), [['same', 'running']])
  assert.deepEqual(refreshed.scheduler?.remote?.jobs.map((job) => [job.trigger, job.state]), [['same', 'completed']])
  assert.deepEqual(refreshed.scheduler?.jobs.map((job) => [job.trigger, job.state]), [['same', 'completed']])
  assert.equal(refreshed.history.jobs.next_cursor, 'older')
})

test('active conversation pushes, older history pages and snapshots stay bounded without dropping the newest tail or misaligning cursors', () => {
  const work = (work_id: string) => ({ work_id, trigger: 't', target_node: 'entry', cwd: '/', title: '', prompt: '', summary: '', outcome: null, result_text: '', failure_reason: null, state: 'running', dispatcher: 'entry', call_ref: 'call', continues: null, parent: null, thread: null, phase: null, resolved: { provider: 'codex', model: null }, dispatched_at_ms: 0, finished_at_ms: null })
  const base = snapshot({
    messages: Array.from({ length: conversationSectionLimit }, (_, index) => message(`m-${index}`, index + 10)),
    works: Array.from({ length: conversationSectionLimit }, (_, index) => work(`w-${index}`)),
    history: { ...completeHistory(), messages: { next_cursor: 'before-m-0', complete: false }, works: { next_cursor: null, complete: true } },
  })

  // 1. Paging past conversationSectionLimit never drops newest rows, creates a gap, or claims bogus complete: true
  const rejectedPage = mergeHistoryPage(base, page('messages', [message('m-older-1', 1), message('m-older-2', 2)], null))
  assert.equal(rejectedPage, base, 'paging past cap keeps newest tail and existing cursor intact')
  assert.equal(rejectedPage.messages.at(-1)?.message_id, `m-${conversationSectionLimit - 1}`)
  assert.deepEqual(rejectedPage.history.messages, { next_cursor: 'before-m-0', complete: false })

  // 2. Live push eviction drops oldest rows and clears complete/next_cursor on evicted sections
  const pushed = mergeConversation(base, parseRecords({
    conversation_id: 'chat', history_authority: 'authority', refresh_metadata: false,
    messages: [message('m-live-1', 10_000), message('m-live-2', 10_001)],
    works: [work('w-live-1'), work('w-live-2')],
  }))
  assert.equal(pushed.messages.length, conversationSectionLimit)
  assert.equal(pushed.messages[0]?.message_id, 'm-2')
  assert.equal(pushed.messages.at(-1)?.message_id, 'm-live-2')
  assert.deepEqual(pushed.history.messages, { next_cursor: null, complete: false }, 'evicted messages clear stale cursor')
  assert.equal(pushed.works.length, conversationSectionLimit)
  assert.equal(pushed.works[0]?.work_id, 'w-2')
  assert.equal(pushed.works.at(-1)?.work_id, 'w-live-2')
  assert.deepEqual(pushed.history.works, { next_cursor: null, complete: false }, 'evicted works clear complete: true')

  // 3. Refresh after push eviction resets cleanly to incoming server window (+ concurrent live pushes) matching incoming.history[section]
  const baseline = pushed
  const pushedDuringRefresh = mergeConversation(pushed, parseRecords({
    conversation_id: 'chat', history_authority: 'authority', refresh_metadata: false,
    messages: [message('m-concurrent', 20_000)],
    works: [],
  }))
  const refreshIncoming = snapshot({
    messages: [message('m-live-1', 10_000), message('m-live-2', 10_001)],
    history: { ...completeHistory(), messages: { next_cursor: 'before-m-live-1', complete: false } },
  })
  const refreshed = mergeConversationSnapshot(pushedDuringRefresh, refreshIncoming, baseline)
  assert.deepEqual(refreshed.messages.map((item) => item.message_id), ['m-live-1', 'm-live-2', 'm-concurrent'], 'resets to incoming window plus concurrent push so rows match cursor')
  assert.deepEqual(refreshed.history.messages, { next_cursor: 'before-m-live-1', complete: false })

  // 4. Snapshot overflow (without prior push eviction) also resets cleanly to incoming window matching its cursor
  const overflowIncoming = snapshot({
    messages: [message(`m-${conversationSectionLimit - 1}`, conversationSectionLimit + 9), message('m-snap-new', 30_000)],
    history: { ...completeHistory(), messages: { next_cursor: 'before-m-511', complete: false } },
  })
  const overflowRefreshed = mergeConversationSnapshot(base, overflowIncoming, base)
  assert.deepEqual(overflowRefreshed.messages.map((item) => item.message_id), [`m-${conversationSectionLimit - 1}`, 'm-snap-new'])
  assert.deepEqual(overflowRefreshed.history.messages, { next_cursor: 'before-m-511', complete: false })
})

test('history control copy stays canonical', () => {
  assert.equal(cancelHistoryLabel('messages'), '取消读取聊天消息')
  assert.equal(loadMoreHistoryLabel('works'), '读取更多工作')
})
