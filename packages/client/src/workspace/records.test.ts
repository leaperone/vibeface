import { completeHistory } from './history-fixture.ts'
import assert from "node:assert/strict"
import type { SessionScope } from './types.ts'
import test from "node:test"
import { parseChanged } from "../lib/progress.ts"
import { parsePrincipal, text } from "../lib/node.ts"
import { activityCopy, activityTriggerLabel, attachmentCountLabel, collaborationCopy, composerAttachLabel, composerCopy, confirmText, contextBytesLine, contextCopy, contextDynamicFingerprintLine, contextGenerationInvalidated, contextStableFingerprintLine, contextStageMissing, conversationCopy, followUp, followUpActionCopy, followUpCopy, followUpRequest, memoryConflictCountLabel, memoryConflictEpochLine, memoryConflictRecordLine, memoryConflictRevisionLine, memoryContinueFromCurrent, memoryControlCopy, memoryEntryMetaLine, memoryMissingCopy, memoryPreferenceCopy, memorySavedLabel, memorySourceEventLine, memorySyncConflictCountLabel, memoryVersionLine, openBackgroundWorkLabel, ownerAwayTitle, queueMainTextCopy, queueMainTextPlaceholder, queueMainTextRefusal, recentRecordsNotice, remoteMemoryConflictLabel, reportProblemCopy, sessionConfigCarryoverCopy, taskAgent, unreadCountLabel, workComposerCopy, workCopy, workFollowUpActionLabel, workStopLabel } from "./labels.ts"
import { botReadiness, confirmReason, parseConversation, parseNodes, parseNotifications, parseOpenWorks, parseQuestions, parseRecords, parseScopeContext, parseWorkDetail, parseWorkspaceHistory, parseWorkspaceState, workChecks } from "./model.ts"
import { answerBody } from './questions.ts'
import { answeredLimit, knownWorksLimit, mergeConversation, mergeWorkspaceState, pruneAnswered, pruneDismissedQuestions, pruneSettledAnswered, recordAnswered, rememberBounded, workspaceStateLimits } from "./records.ts"
import { mergeConversationSnapshot } from "./history.ts"
import type { NodeInfo } from "./types.ts"

const mainScope: SessionScope = { kind: 'main' }

test('conversation parsing retains the event author instead of deriving ownership from a user role', () => {
  const parsed = parseConversation({ ...shown, messages: [{ message_id: 'message', event_hash: 'a'.repeat(64), author: 'verified-client', role: 'user', text: '我的偏好', created_at_ms: 1 }] }, 'chat')
  assert.equal(parsed.messages[0]?.author, 'verified-client')
})

const rank = (lamport: number) => `${String(lamport).padStart(20, "0")}:${"0".repeat(20)}:h${lamport}`
const message = (message_id: string, lamport: number) => ({ message_id, role: "user", text: message_id, event_hash: `e-${message_id}`, created_at_ms: lamport, rank: rank(lamport) })
const work = (work_id: string, extra: Record<string, unknown> = {}) => ({
  dispatcher: 'gateway', call_ref: 'dispatch',
  continues: null, parent: null,
  thread: null, phase: null, dispatched_at_ms: 0, finished_at_ms: null,
  work_id, trigger: "t", target_node: "worker", cwd: "/w", title: "", prompt: "p", state: "running", summary: "", outcome: null, result_text: "", failure_reason: null, kind: "codex", resolved: { provider: "codex", model: null }, ...extra,
})
const question = (question_id: string, conversation_id: string, answer: unknown = null) => ({
  question_id, conversation_id, bot: null, severity: "info", text: "?", choices: [],
  target: { kind: 'bot_main', bot_id: 'bot' },
  about: { node: "n", agent: "codex", session_id: "s", cwd: "/", summary: "" }, author: "n", created_at_ms: 1, answer,
})
const shown = parseConversation({
  history_authority: "authority", history: completeHistory(),
  conversation: { conversation_id: "chat", title: "", owner: "gateway", owner_epoch: 1 },
  messages: [message("m1", 1), message("m3", 3)], works: [work("w1"), work("w2")],
  deliveries: [{ state: "dispatch_waiting", work_id: "w9", target_node: "worker", cwd: "/w" }, { state: "stop_waiting", work_id: "w1", target_node: "worker" }],
  scheduler: { jobs: [{ scope: mainScope, trigger: "a", state: "queued" }], scope_jobs: [], unanswered: ["m1"] }, checks: [], local_node: "gateway", changes: [], overwritten: [], bot_settings: { skills: [], schedules: [], memory: [], memory_sync_conflicts: { items: [], has_more: false } }, sent: [], sent_coverage: { scope: 'main', omitted: 0 },
  questions: [], sessions: [],
}, "chat")
const records = (extra: Record<string, unknown> = {}) => {
  const event = parseChanged({
    type: "records", history_authority: "authority", refresh_metadata: true, conversation_id: "chat", messages: [], works: [], ...extra,
  })
  assert.equal(event.type, "records")
  return parseRecords(event.type === "records" ? event.value : null)
}

test('response parsers retain their text, numeric and error boundaries', () => {
  const principal = { network_id: 'a'.repeat(64), device_id: 'b'.repeat(64), source: 'membership', can_manage: false, epoch: 1 }
  assert.equal(parsePrincipal(principal).epoch, 1)
  assert.throws(() => parsePrincipal({ ...principal, epoch: 0 }), { message: '设备返回的编号或版本无效。' })
  assert.throws(() => text(''), { message: '文本缺失或格式无效。' })
  assert.equal(parseNotifications({ notifications: [{ notification_id: 'n', conversation_id: 'chat', kind: 'message', text: '' }] })[0].text, '')
  const state = { channels: [], tasks: [], assignments: [], inputs: [], coverage: { limit: 0, truncated: false } }
  assert.equal(parseWorkspaceState(state).coverage.limit, 0)
  assert.throws(() => parseWorkspaceState({ ...state, channels: {} }), { message: '设备返回的内容缺少列表。' })
  assert.throws(() => parseWorkspaceState({ ...state, coverage: { limit: 0, truncated: 'false' } }), { message: '设备返回的内容缺少开关值。' })
  assert.throws(() => parseWorkspaceState([]), { message: '设备返回的内容格式不对。' })
})

test("task labels use the accepted provider and leave summaries unknown", () => {
  const accepted = records({ works: [work("frozen", { kind: "task", resolved: { provider: "claude", model: null } })] }).works[0]
  assert.equal(taskAgent(accepted), "claude")
  assert.equal(taskAgent({ kind: "task" }), null)
  assert.equal(taskAgent({ kind: "pi" }), "pi")
})

test('scoped workspace reads retain sibling tasks without claiming complete global coverage', () => {
  const task = (task_id: string, revision = 1) => ({ task_id, root_task_id: task_id, owner_bot: 'bot', title: task_id, request: '请求', expected_result: '', source_events: [], dependencies: [], reply_only: false, revision, action: 'continue', request_event: 'request', event_hash: `event-${revision}`, created_at_ms: 1, updated_at_ms: revision, state: 'not_started' })
  const snapshot = (tasks: unknown[]) => parseWorkspaceState({ channels: [], tasks, assignments: [], inputs: [], coverage: { limit: 20, truncated: false } })
  const first = mergeWorkspaceState(null, snapshot([task('one')]), true)
  assert.equal(first.coverage.truncated, true, 'a complete task read is still an incomplete workspace')
  const second = mergeWorkspaceState(first, snapshot([task('two'), task('one', 2)]), true)
  const stale = mergeWorkspaceState(second, snapshot([task('one')]), true)
  assert.deepEqual(stale.tasks.map((item) => [item.task_id, item.revision]), [['one', 2], ['two', 1]])
  assert.equal(stale.coverage.truncated, true)
})

test('scoped channel and task merges compare against all loaded revisions and preserve duplicate positions', () => {
  const snapshot = (rows: { id: string; revision: number; title: string }[]) => parseWorkspaceState({
    channels: rows.map(({ id, revision, title }) => ({ channel_id: id, revision, title, purpose: '', members: [], coordinator_bot: 'bot', coordinator_node: 'node', owner_epoch: 1, event_hash: title, created_at_ms: 1 })),
    tasks: rows.map(({ id, revision, title }) => ({ task_id: id, revision, title, root_task_id: id, owner_bot: 'bot', request: '', expected_result: '', source_events: [], dependencies: [], reply_only: false, action: 'continue', request_event: 'request', event_hash: title, created_at_ms: 1, updated_at_ms: 1, state: 'cancelled' })),
    assignments: [], inputs: [], coverage: { limit: 20, truncated: false },
  })
  const current = snapshot([
    { id: 'keep', revision: 2, title: 'untouched' },
    { id: 'duplicate', revision: 5, title: 'old-high' },
    { id: 'duplicate', revision: 2, title: 'old-low' },
    { id: 'stale', revision: 2, title: 'stale-low' },
    { id: 'stale', revision: 7, title: 'stale-high' },
  ])
  const changed = snapshot([
    { id: 'duplicate', revision: 3, title: 'rejected' },
    { id: 'duplicate', revision: 5, title: 'first-accepted' },
    { id: 'duplicate', revision: 9, title: 'later-accepted' },
    { id: 'new', revision: 9, title: 'new-first' },
    { id: 'new', revision: 1, title: 'new-second' },
    { id: 'stale', revision: 6, title: 'also-rejected' },
  ])
  const merged = mergeWorkspaceState(current, changed, true)
  const expected = [
    ['keep', 2, 'untouched'], ['duplicate', 5, 'first-accepted'], ['duplicate', 5, 'first-accepted'],
    ['stale', 2, 'stale-low'], ['stale', 7, 'stale-high'], ['new', 9, 'new-first'], ['new', 1, 'new-second'],
  ]
  assert.deepEqual(merged.channels.map((item) => [item.channel_id, item.revision, item.title]), expected)
  assert.deepEqual(merged.tasks.map((item) => [item.task_id, item.revision, item.title]), expected)
  assert.deepEqual(current.tasks.map((item) => item.title), ['untouched', 'old-high', 'old-low', 'stale-low', 'stale-high'])
  assert.deepEqual(mergeWorkspaceState(merged, snapshot([]), true), merged, 'omitted rows, including cancelled tasks, are retained on scoped reads')
  assert.deepEqual(mergeWorkspaceState(null, changed).channels.map((item) => item.title), ['rejected', 'first-accepted', 'later-accepted', 'new-first', 'new-second', 'also-rejected'])
})

test('scoped assignments and queued inputs replace every existing duplicate with the first incoming row', () => {
  const snapshot = (rows: { id: string; label: string; cancelled: boolean }[]) => parseWorkspaceState({
    channels: [], tasks: [], coverage: { limit: 20, truncated: false },
    assignments: rows.map(({ id, label }) => ({ assignment_id: id, task_id: 'task', started_revision: 1, bot_id: 'bot', execution_node: 'node', bot_owner_epoch: 1, basis: {}, resource_roots: [], automatic: false, state: 'stopped', event_hash: label, created_at_ms: 1 })),
    inputs: rows.map(({ id, label, cancelled }) => ({ input: { message_id: id, target: { kind: 'task', task_id: 'task' }, intent: 'continue', sequence: 1, text: label, report_results: true }, conversation_id: 'chat', source_event: label, control_event: label, effective_order: 1, deferred: false, cancelled })),
  })
  const current = snapshot([{ id: 'same', label: 'old-first', cancelled: false }, { id: 'keep', label: 'untouched', cancelled: false }, { id: 'same', label: 'old-last', cancelled: false }])
  const changed = snapshot([{ id: 'new', label: 'new-first', cancelled: false }, { id: 'same', label: 'first-update', cancelled: true }, { id: 'new', label: 'new-last', cancelled: true }, { id: 'same', label: 'ignored-update', cancelled: false }])
  const merged = mergeWorkspaceState(current, changed, true)
  assert.deepEqual(merged.assignments.map((item) => [item.assignment_id, item.event_hash]), [
    ['same', 'first-update'], ['keep', 'untouched'], ['same', 'first-update'], ['new', 'new-first'], ['new', 'new-last'],
  ])
  assert.deepEqual(merged.inputs.map((item) => [item.input.message_id, item.input.text, item.cancelled]), [
    ['same', 'first-update', true], ['keep', 'untouched', false], ['same', 'first-update', true], ['new', 'new-first', false], ['new', 'new-last', true],
  ])
  assert.deepEqual(mergeWorkspaceState(merged, snapshot([]), true), merged)
})

test('unscoped full workspace snapshots prune omitted items while protecting higher revisions', () => {
  const channel = (channel_id: string, revision = 1, title = channel_id) => ({ channel_id, revision, title, purpose: '', members: [], coordinator_bot: 'bot', coordinator_node: 'node', owner_epoch: 1, event_hash: title, created_at_ms: 1 })
  const task = (task_id: string, revision = 1, title = task_id) => ({ task_id, root_task_id: task_id, owner_bot: 'bot', title, request: '请求', expected_result: '', source_events: [], dependencies: [], reply_only: false, revision, action: 'continue', request_event: 'request', event_hash: title, created_at_ms: 1, updated_at_ms: revision, state: 'not_started' })
  const assignment = (assignment_id: string, task_id: string) => ({ assignment_id, task_id, started_revision: 1, bot_id: 'bot', execution_node: 'node', bot_owner_epoch: 1, basis: {}, resource_roots: [], automatic: false, state: 'stopped', event_hash: assignment_id, created_at_ms: 1 })
  const input = (message_id: string, task_id?: string) => ({ input: { message_id, target: task_id ? { kind: 'task', task_id } : { kind: 'bot_main', bot_id: 'bot' }, intent: 'continue', sequence: 1, text: message_id, report_results: true }, conversation_id: 'chat', source_event: message_id, control_event: message_id, effective_order: 1, deferred: false, cancelled: false })
  const current = parseWorkspaceState({
    channels: [channel('c-old', 1), channel('c-keep', 5, 'local-newer')],
    tasks: [task('t-old', 1), task('t-keep', 4, 'local-newer')],
    assignments: [assignment('a-old', 't-old'), assignment('a-keep', 't-keep')],
    inputs: [input('i-old', 't-old'), input('i-keep', 't-keep'), input('i-main')],
    coverage: { limit: 128, truncated: false },
  })
  const next = parseWorkspaceState({
    channels: [channel('c-keep', 3, 'server-stale'), channel('c-new', 1)],
    tasks: [task('t-keep', 2, 'server-stale'), task('t-new', 1)],
    assignments: [assignment('a-new', 't-new')],
    inputs: [input('i-new', 't-new')],
    coverage: { limit: 128, truncated: false },
  })
  const replaced = mergeWorkspaceState(current, next, false)
  assert.deepEqual(replaced.channels.map((item) => [item.channel_id, item.revision, item.title]), [['c-keep', 5, 'local-newer'], ['c-new', 1, 'c-new']])
  assert.deepEqual(replaced.tasks.map((item) => [item.task_id, item.revision, item.title]), [['t-keep', 4, 'local-newer'], ['t-new', 1, 't-new']])
  assert.deepEqual(replaced.assignments.map((item) => item.assignment_id), ['a-new'])
  assert.deepEqual(replaced.inputs.map((item) => item.input.message_id), ['i-new'])
  const empty = mergeWorkspaceState(replaced, parseWorkspaceState({ channels: [], tasks: [], assignments: [], inputs: [], coverage: { limit: 128, truncated: false } }), false)
  assert.deepEqual(empty.channels, [])
  assert.deepEqual(empty.tasks, [])
  assert.deepEqual(empty.assignments, [])
  assert.deepEqual(empty.inputs, [])
})

test('truncated unscoped and scoped workspace merges bound collections and prune covered stale rows', () => {
  const channel = (channel_id: string) => ({ channel_id, revision: 1, title: channel_id, purpose: '', members: [], coordinator_bot: 'bot', coordinator_node: 'node', owner_epoch: 1, event_hash: channel_id, created_at_ms: 1 })
  const task = (task_id: string, updated_at_ms = 1) => ({ task_id, root_task_id: task_id, owner_bot: 'bot', title: task_id, request: '请求', expected_result: '', source_events: [], dependencies: [], reply_only: false, revision: 1, action: 'continue', request_event: 'request', event_hash: task_id, created_at_ms: 1, updated_at_ms, state: 'not_started' })
  const assignment = (assignment_id: string, task_id: string) => ({ assignment_id, task_id, started_revision: 1, bot_id: 'bot', execution_node: 'node', bot_owner_epoch: 1, basis: {}, resource_roots: [], automatic: false, state: 'stopped', event_hash: assignment_id, created_at_ms: 1 })
  const input = (message_id: string, task_id?: string) => ({ input: { message_id, target: task_id ? { kind: 'task', task_id } : { kind: 'bot_main', bot_id: 'bot' }, intent: 'continue', sequence: 1, text: message_id, report_results: true }, conversation_id: 'chat', source_event: message_id, control_event: message_id, effective_order: 1, deferred: false, cancelled: false })
  const base = parseWorkspaceState({
    channels: Array.from({ length: workspaceStateLimits.channels }, (_, index) => channel(`c-${index}`)),
    tasks: Array.from({ length: workspaceStateLimits.tasks }, (_, index) => task(`t-${index}`, index)),
    assignments: [assignment('a-0', 't-0'), assignment('a-covered-stale', 't-5'), assignment('a-sibling', 't-10')],
    inputs: [input('i-0', 't-0'), input('i-covered-stale', 't-5'), input('i-main-stale'), input('i-sibling', 't-10')],
    coverage: { limit: 100, truncated: true },
  })
  const truncated = mergeWorkspaceState(base, parseWorkspaceState({
    channels: [channel('c-extra-1'), channel('c-extra-2')],
    tasks: [task('t-5', 999), task('t-extra-1', 1000)],
    assignments: [assignment('a-covered-fresh', 't-5')],
    inputs: [input('i-covered-fresh', 't-5')],
    coverage: { limit: 2, truncated: true },
  }), false)
  assert.equal(truncated.channels.length, workspaceStateLimits.channels)
  assert.equal(truncated.tasks.length, workspaceStateLimits.tasks)
  assert.ok(truncated.channels.some((item) => item.channel_id === 'c-extra-1'))
  assert.ok(truncated.tasks.some((item) => item.task_id === 't-extra-1'))
  assert.ok(!truncated.tasks.some((item) => item.task_id === 't-0'), 'oldest untouched task is evicted')
  assert.ok(!truncated.assignments.some((item) => item.assignment_id === 'a-0'), 'assignments for evicted tasks are pruned')
  assert.ok(!truncated.assignments.some((item) => item.assignment_id === 'a-covered-stale'), 'stale assignments for tasks covered by the snapshot are pruned')
  assert.ok(truncated.assignments.some((item) => item.assignment_id === 'a-sibling'), 'sibling task assignments stay retained')
  assert.ok(!truncated.inputs.some((item) => item.input.message_id === 'i-0' || item.input.message_id === 'i-covered-stale' || item.input.message_id === 'i-main-stale'))
  assert.ok(truncated.inputs.some((item) => item.input.message_id === 'i-sibling'))
  assert.ok(truncated.inputs.some((item) => item.input.message_id === 'i-covered-fresh'))

  const scopedOverflow = mergeWorkspaceState(truncated, parseWorkspaceState({
    channels: [],
    tasks: [task('t-scoped-new', 2000)],
    assignments: Array.from({ length: workspaceStateLimits.assignments + 5 }, (_, index) => assignment(`a-bulk-${index}`, 't-scoped-new')),
    inputs: Array.from({ length: workspaceStateLimits.inputs + 5 }, (_, index) => input(`i-bulk-${index}`, 't-scoped-new')),
    coverage: { limit: 10, truncated: false },
  }), true)
  assert.equal(scopedOverflow.tasks.length, workspaceStateLimits.tasks)
  assert.ok(scopedOverflow.tasks.some((item) => item.task_id === 't-scoped-new'))
  assert.equal(scopedOverflow.assignments.length, workspaceStateLimits.assignments + 5, 'incoming rows are never dropped below their own count')
  assert.equal(scopedOverflow.inputs.length, workspaceStateLimits.inputs + 5)
})

test('bounded knownWorks, answered and dismissedQuestions helpers evict and prune stale entries', () => {
  const works = new Map<string, number>()
  for (let index = 0; index < knownWorksLimit + 5; index += 1) rememberBounded(works, `w-${index}`, index, knownWorksLimit)
  assert.equal(works.size, knownWorksLimit)
  assert.equal(works.has('w-0'), false)
  assert.equal(works.has('w-4'), false)
  assert.equal(works.has('w-5'), true)
  rememberBounded(works, 'w-5', 500, knownWorksLimit)
  rememberBounded(works, 'w-extra', 999, knownWorksLimit)
  assert.equal(works.has('w-5'), true, 're-inserting refreshes LRU recency')
  assert.equal(works.has('w-6'), false, 'least recently used entry is evicted')

  let answered: Readonly<Record<string, string>> = {}
  for (let index = 0; index < answeredLimit + 3; index += 1) answered = recordAnswered(answered, `q-${index}`, `answer-${index}`)
  assert.equal(Object.keys(answered).length, answeredLimit)
  assert.equal('q-0' in answered, false)
  assert.equal(answered[`q-${answeredLimit + 2}`], `answer-${answeredLimit + 2}`)
  const openIds = new Set([`q-${answeredLimit + 2}`])
  const pruned = pruneAnswered(answered, openIds)
  assert.deepEqual(pruned, { [`q-${answeredLimit + 2}`]: `answer-${answeredLimit + 2}` })
  assert.equal(pruneAnswered(pruned, openIds), pruned, 'no-op prune preserves object identity')

  const openQ = parseQuestions({ questions: [question('q-open', 'chat')] })[0]
  const settledQ = parseQuestions({ questions: [question('q-settled', 'chat', { message_id: 'a-q-settled', text: '好的', author: 'client', created_at_ms: 2 })] })[0]
  const withBoth = { 'q-open': '继续', 'q-settled': '好的' }
  assert.deepEqual(pruneSettledAnswered(withBoth, [openQ, settledQ]), { 'q-open': '继续' })
  const onlyOpen = { 'q-open': '继续' }
  assert.equal(pruneSettledAnswered(onlyOpen, [openQ]), onlyOpen)

  const dismissed = pruneDismissedQuestions(
    new Set([JSON.stringify(['chat', 'q-closed']), JSON.stringify(['chat', 'q-open'])]),
    new Set([JSON.stringify(['chat', 'q-server-closed']), JSON.stringify(['chat', 'q-open-2'])]),
    parseQuestions({ questions: [question('q-open', 'chat'), question('q-open-2', 'chat'), question('q-closed', 'chat', { message_id: 'a-q-closed', text: '已答', author: 'client', created_at_ms: 2 })] }),
  )
  assert.deepEqual([...dismissed].sort(), [JSON.stringify(['chat', 'q-open']), JSON.stringify(['chat', 'q-open-2'])])
})

test('an Assignment result declaration does not become a verified completed result', () => {
  const assignment = { assignment_id: 'assignment', task_id: 'task', started_revision: 1, bot_id: 'bot', execution_node: 'node', bot_owner_epoch: 1, basis: { author: 4 }, resource_roots: ['/project'], automatic: false, accepted_revision: 1, adopted_revision: 1, completed_revision: null, trigger_message_id: 'input', source_event: 'source', submitted_result: { revision: 2, text: 'Agent声明已完成', event_hash: 'declared-result' }, state: 'adopted', result: null, event_hash: 'assignment-event', created_at_ms: 1 }
  const state = parseWorkspaceState({ channels: [], tasks: [], assignments: [assignment], inputs: [], coverage: { limit: 20, truncated: false } })
  assert.equal(state.assignments[0].state, 'adopted')
  assert.equal(state.assignments[0].result, undefined)
  assert.equal(state.assignments[0].completed_revision, undefined)
  assert.equal(state.assignments[0].submitted_result?.revision, 2)
  assert.deepEqual(state.assignments[0].basis, { author: 4 })
})

test('workspace history validates the exact event kind and verified speaker', () => {
  const body = { type: 'input_posted', report_results: true, message_id: 'm', target: { kind: 'task', task_id: 'one' }, intent: 'continue', sequence: 1, expected_revision: 1, text: '只属于此任务' }
  const event = { event_hash: 'event', created_at_ms: 1, scope_id: 'chat', kind: 'input_posted', body, speaker: { kind: 'human', device_id: 'client' } }
  const history = parseWorkspaceHistory({ history_authority: 'workspace-authority', events: [event], next_cursor: 'older', complete: false, coverage: { limit: 20, truncated: true, scope: 'task' } })
  assert.equal(history.coverage.truncated, true)
  assert.deepEqual(history.events[0].speaker, { kind: 'human', device_id: 'client' })
  assert.equal(history.events[0].body.type === 'input_posted' && history.events[0].body.target.kind, 'task')
  assert.throws(() => parseWorkspaceHistory({ ...history, events: [{ ...event, kind: 'message_posted' }] }))
  assert.throws(() => parseWorkspaceHistory({ ...history, events: [{ ...event, speaker: { kind: 'bot', device_id: 'node' } }] }))
  const unavailable = { conversation_id: 'chat', target: body.target, available: false, context: null, reason: 'owner_unreachable' }
  assert.deepEqual(parseScopeContext(unavailable), unavailable)
  assert.throws(() => parseScopeContext({ ...unavailable, available: true }))
})

test('Main snapshots and pushed records exclude Task messages and replies while keeping Main inputs', () => {
  const taskTarget = { kind: 'task', task_id: 'task' }
  const main = { ...message('main', 4), target: { kind: 'bot_main', bot_id: 'bot' } }
  const taskMessages = [{ ...message('task-input', 5), target: taskTarget }, { ...message('task-reply', 6), role: 'assistant', in_reply_to: 'task-input', target: taskTarget }]
  const questions = [question('main-question', 'chat'), { ...question('task-question', 'chat'), target: taskTarget }, { ...question('unknown-question', 'chat'), target: undefined }]
  const update = records({ messages: [main, ...taskMessages] })
  const next = mergeConversation(shown, update)
  assert.deepEqual(next.messages.map((item) => item.message_id), ['m1', 'm3', 'main'])
  assert.deepEqual(parseQuestions({ questions }).map((item) => item.question_id), ['main-question', 'task-question', 'unknown-question'])
  const snapshot = parseConversation({ ...shown, messages: [main, ...taskMessages], questions, scheduler: { jobs: [{ scope: { kind: 'workspace_task', task_id: 'task' }, trigger: 'task-input', state: 'running' }, { scope: mainScope, trigger: 'main', state: 'queued' }], scope_jobs: [], unanswered: [] }, deliveries: [] }, 'chat')
  assert.deepEqual(snapshot.messages.map((item) => item.message_id), ['main'])
  assert.deepEqual(snapshot.scheduler?.jobs.map((item) => item.trigger), ['main'])
  assert.throws(() => mergeConversation(shown, { ...update, conversation_id: 'another-chat' }))
})

test('global open works and confirmation cards retain their exact ChannelTask source', () => {
  const target = { kind: 'channel_task', channel_id: 'channel', task_id: 'task', bot_id: 'bot' }
  const works = parseOpenWorks({ works: [{ ...work('channel-work', { state: 'unverified', outcome: 'unverified', target }), conversation_id: 'chat' }] })
  assert.deepEqual(works[0].target, target)
  assert.equal(works[0].prompt, 'p')
  const checks = workChecks(works, [])
  assert.equal(checks.length, 1)
  assert.deepEqual(checks[0].kind === 'work' && checks[0].target, target)
})

test('scope_jobs preserves registered Routine metadata without exposing private ManagerJob fields', () => {
  const routine = { conversation_id: 'chat', trigger: 'schedule:routine:1', kind: 'schedule', scope: { kind: 'routine', trigger: 'schedule:routine:1' }, state: 'running', sequence: 2, lane: 'schedule_routine', source_node: 'owner', owner: 'owner', message_id: null, reply_message_id: 'routine-reply', context: { private: 'private-context' }, failure: { detail: 'private-failure' }, partial_text: 'private-stream' }
  const snapshot = parseConversation({ ...shown, deliveries: [], scheduler: { jobs: shown.scheduler?.jobs ?? [], scope_jobs: [routine], unanswered: [] }, sent: [{ message_id: 's1', to: 'other', text: 'Check', created_at_ms: 1, trigger: 'message:m1' }, { message_id: 's2', to: 'other', text: 'Again', created_at_ms: 2 }], sent_coverage: { scope: 'main', omitted: 2 } }, 'chat')
  assert.deepEqual(snapshot.sent.map((item) => item.trigger), ['message:m1', undefined])
  assert.equal(snapshot.scopeJobs[0].scope.kind, 'routine')
  assert.equal(snapshot.scopeJobs[0].message_id, null)
  assert.deepEqual(snapshot.scheduler?.jobs.map((job) => job.trigger), ['a'])
  assert(!JSON.stringify(snapshot.scopeJobs).includes('private-'))
  const changed = parseConversation({ ...snapshot, scheduler: { ...snapshot.scheduler, scope_jobs: [{ ...routine, state: 'queued', sequence: 3 }] }, sent_coverage: { scope: 'main', omitted: 3 } })
  const updated = mergeConversationSnapshot(snapshot, changed, snapshot)
  assert.equal(updated.scopeJobs.length, 1)
  assert.equal(updated.scopeJobs[0].sequence, 3)
  assert.equal(updated.scheduler?.scope_jobs[0].state, 'queued')
  assert.equal(updated.sent_coverage.omitted, 3)
  assert.throws(() => parseConversation({ ...snapshot, scheduler: { ...snapshot.scheduler, scope_jobs: [{ ...routine, conversation_id: 'another-chat' }] } }))
})

test('an exact shared Work detail can include an ended Work while keeping coverage incomplete', () => {
  const detail = parseWorkDetail({ work: { ...work('ended', { state: 'finished', outcome: 'completed', result_text: '已完成的共享结果' }), conversation_id: 'chat', target: { kind: 'task', task_id: 'source-task' }, source_events: ['dispatch-event', 'finished-event'] }, subagents: [], coverage: { source: 'shared_history', complete: false } })
  assert.equal(detail.work.work_id, 'ended')
  assert.equal(detail.work.result_text, '已完成的共享结果')
  assert.deepEqual(detail.work.target, { kind: 'task', task_id: 'source-task' })
  assert.deepEqual(detail.work.source_events, ['dispatch-event', 'finished-event'])
  assert.equal(detail.coverage.complete, false)
  assert.equal(parseWorkDetail({ ...detail, work: { ...detail.work, target: null } }).work.target, null)
  assert.throws(() => parseWorkDetail({ ...detail, coverage: { source: 'native_transcript', complete: true } }))
  assert.throws(() => parseWorkDetail({ ...detail, work: { ...detail.work, source_events: Array.from({ length: 65 }, (_, index) => `event-${index}`) } }))
})

test('a work keeps its own worktree and a wait for its directory', () => {
  const isolation = { kind: 'worktree', source: '/repo', worktree: '/data/works/w', branch: 'vibeface/w' }
  const detail = (extra: Record<string, unknown>) => parseWorkDetail({ work: { ...work('held', { state: 'accepted', phase: 'waiting', summary: '等待正在使用的工作目录释放', ...extra }), conversation_id: 'chat', target: null, source_events: [] }, subagents: [], coverage: { source: 'shared_history', complete: false } }).work
  const held = detail({ isolation })
  assert.deepEqual(held.isolation, isolation)
  assert.equal(held.phase, 'waiting')
  assert.equal(held.state, 'accepted')
  assert.equal('isolation' in detail({}), false)
  assert.throws(() => detail({ isolation: { ...isolation, kind: 'copy' } }))
  assert.throws(() => detail({ isolation: { kind: 'worktree', source: '/repo' } }))
})

test('work subagent details retain only safe fields and validate attribution and reported usage', () => {
  const progress = { parent_tool_use_id: 'parent-a', status: 'completed', tools: [{ tool_use_id: 'tool-a', kind: 'command', status: 'failed' }], usage: { input_tokens: 20, output_tokens: 7, cache_creation_input_tokens: 0, cache_read_input_tokens: null } }
  const value = { work: { ...work('child-work'), conversation_id: 'chat', target: null, source_events: [] }, subagents: [{ attempt_id: 'attempt-a', progress }, { attempt_id: 'attempt-b', progress: { ...progress, usage: null } }], coverage: { source: 'shared_history', complete: false } }
  const detail = parseWorkDetail(value)
  assert.deepEqual(detail.subagents, value.subagents)
  assert.equal(detail.subagents[1].progress.usage, null)
  const safe = parseWorkDetail({ ...value, subagents: [{ attempt_id: 'attempt-a', progress: { ...progress, text: 'private-text', input: 'private-params', output: 'private-output', reasoning: 'private-reasoning' } }] })
  assert(!JSON.stringify(safe).includes('private-'))
  assert.throws(() => parseWorkDetail({ ...value, subagents: [value.subagents[0], value.subagents[0]] }))
  assert.throws(() => parseWorkDetail({ ...value, subagents: [{ attempt_id: 'invalid attempt', progress }] }))
  assert.throws(() => parseWorkDetail({ ...value, subagents: [{ attempt_id: 'attempt-a', progress: { ...progress, usage: { ...progress.usage, input_tokens: -1 } } }] }))
  assert.throws(() => parseWorkDetail({ ...value, subagents: [{ attempt_id: 'attempt-a', progress: { ...progress, tools: [{ ...progress.tools[0], kind: 'private-tool-name' }] } }] }))
})

test('native approval choices retain their bound action and answers remain readable labels', () => {
  const choices = [{ label: '允许本次', action: 'allow_once' }, { label: '拒绝', action: 'deny' }]
  const [approval] = parseQuestions({ questions: [{ ...question('native-approval', 'chat'), choices }] })
  assert.deepEqual(approval.choices, choices)
  const answer = answerBody(approval.question_id, approval.choices[0].label)
  assert.equal(answer.text, '允许本次')
  assert.equal('action' in answer, false)
  const [ordinary] = parseQuestions({ questions: [{ ...question('ordinary', 'chat'), choices: [{ label: '继续' }] }] })
  assert.equal('action' in ordinary.choices[0], false)
  assert.throws(() => parseQuestions({ questions: [{ ...question('invalid', 'chat'), choices: [{ label: '允许全部', action: 'allow_all' }] }] }))
})

test("a bounded push merges exact rows and retains loaded metadata until the snapshot refresh", () => {
  const next = mergeConversation(shown, records({ messages: [message('m2', 2)], works: [work('w2', { state: 'finished', outcome: 'completed' })] }))
  assert.deepEqual(next.messages.map((item) => item.message_id), ['m1', 'm2', 'm3'])
  assert.deepEqual(next.works.map((item) => [item.work_id, item.outcome, item.stop]), [['w1', null, 'stop_waiting'], ['w2', 'completed', undefined], ['w9', null, undefined]])
  assert.equal(next.scheduler, shown.scheduler)
  assert.equal(next.questions, shown.questions)
  assert.equal(next.bot_settings, shown.bot_settings)
  assert.equal(mergeConversation(next, records({ messages: [message('m2', 2)] })).messages.length, 3)
})

test('pushed records retain duplicate rows with first-update precedence and shared message rank order', () => {
  const current = { ...shown, deliveries: [],
    messages: records({ messages: [message('same', 3), message('keep', 2), message('same', 4)] }).messages,
    works: records({ works: [work('same', { summary: 'old-first' }), work('keep'), work('same', { summary: 'old-last' })] }).works,
  }
  const changed = records({
    messages: [{ ...message('same', 5), text: 'first-update' }, { ...message('same', 1), text: 'ignored-update' }, { ...message('new', 6), text: 'new-first' }, { ...message('new', 1), text: 'new-last' }],
    works: [work('same', { summary: 'first-update' }), work('same', { summary: 'ignored-update' }), work('new', { summary: 'new-first' }), work('new', { summary: 'new-last' })],
  })
  const merged = mergeConversation(current, changed)
  assert.deepEqual(merged.messages.map((item) => [item.message_id, item.text]), [
    ['new', 'new-last'], ['keep', 'keep'], ['same', 'first-update'], ['same', 'first-update'], ['new', 'new-first'],
  ])
  assert.deepEqual(merged.works.map((item) => [item.work_id, item.summary]), [
    ['same', 'first-update'], ['keep', ''], ['same', 'first-update'], ['new', 'new-first'], ['new', 'new-last'],
  ])
  assert.deepEqual(mergeConversation(merged, records()), merged)
  assert.deepEqual(current.messages.map((item) => item.rank), [rank(3), rank(2), rank(4)])
})

test("context state and queue reasons survive records without replacing a remote owner's context", () => {
  const context = {
    scope: mainScope,
    sources: [{ kind: 'message', event_id: 'source', author: 'client', seq: 1, reference: 'm1', prompt: 'private-source-prompt' }], sources_omitted: 2,
    inputs: [{ message_id: 'm2', source_event: 'input-source', stage: 'provider_accepted', actual_turn_id: null, expected_turn_id: 'expected-turn', accepted_at_ms: 1 }], inputs_omitted: 1,
    attempt_id: 'attempt', provider: 'codex', stage: 'compiled', session_generation: 2,
    stable_fingerprint: 'a'.repeat(64), dynamic_fingerprint: 'b'.repeat(64),
    stable_bytes: 100, dynamic_bytes: 200, invalidation_reason: 'stable_prompt_or_provider_changed',
    coverage: { messages_omitted: 3, works_omitted: 0, dispatches_omitted: 1, questions_omitted: 0, attachments_omitted: 0, memory_omitted: 2, checkpoint_omitted: 1, handoff_omitted: 0, pending_checks_omitted: 2, bot_indexes_omitted: { skills: 3 }, history_retrieval: 'context' },
    session_status: { resumable: true, pending_generation: true, native_id: 'private-native-id' },
    native_token: 'must-not-enter-client-state', rendered: 'private context',
  }
  const conflict = { history_id: 'conflict-1', call_ref: 'remember', memory_id: 'memory', expected_epoch: 1, actual_epoch: 1, expected_revision: '', actual_revision: 'new', reason: 'revision_changed' }
  const memory = { memory_id: 'memory', text: '已保存的事实', metadata: { epoch: 1, revision: 'c'.repeat(64), control_revision: 1, origin: 'user', user_controlled: true, essential: false, source_event_hash: 'd'.repeat(64), native_token: 'private-memory-token' } }
  const sync = { items: [{ memory_id: 'memory', losing_revision: 'a'.repeat(64), winning_revision: 'c'.repeat(64), losing_event_hash: 'b'.repeat(64), winning_event_hash: 'd'.repeat(64), reason: 'user_protected', text: 'private-conflict-text', signature: 'private-conflict-signature' }], has_more: true }
  const snapshot = (extra: Record<string, unknown> = {}) => parseConversation({ ...shown,
    scheduler: { jobs: [{ scope: mainScope, trigger: 'a', state: 'queued', lane: 'main', hold_reason: 'active_turn', pending_check: false, context }], scope_jobs: [], unanswered: [], context },
    bot_settings: { ...shown.bot_settings, memory: [memory], memory_staged_count: 2, memory_conflicts: [conflict], memory_sync_conflicts: sync }, ...extra,
  })
  const next = snapshot()
  assert.equal(next.scheduler?.context?.stage, 'compiled')
  assert.deepEqual(next.scheduler?.context?.scope, mainScope)
  assert.equal(next.scheduler?.context?.inputs[0].stage, 'provider_accepted')
  assert.equal(next.scheduler?.context?.inputs[0].actual_turn_id, null)
  assert.equal(next.scheduler?.context?.sources_omitted, 2)
  const taskContext = parseScopeContext({ conversation_id: 'chat', target: { kind: 'task', task_id: 'task' }, available: true, context: { ...context, scope: { kind: 'workspace_task', task_id: 'task' } }, reason: null })
  assert.equal(taskContext.available && taskContext.context.scope.kind, 'workspace_task')
  assert.throws(() => parseScopeContext({ conversation_id: 'chat', target: { kind: 'task', task_id: 'task' }, available: true, context, reason: null }))
  assert.deepEqual(next.scheduler?.context?.coverage, context.coverage)
  assert.deepEqual(next.scheduler?.context?.session_status, { resumable: true, pending_generation: true })
  assert.equal(next.scheduler?.jobs[0].hold_reason, 'active_turn')
  assert.equal(next.scheduler?.jobs[0].context?.session_generation, 2)
  assert.deepEqual(next.bot_settings.memory_conflicts, [conflict])
  assert.equal(next.bot_settings.memory_staged_count, 2)
  assert.equal(next.bot_settings.memory_sync_conflicts.items[0].reason, 'user_protected')
  for (const privateValue of ['private-source-prompt', 'must-not-enter-client-state', 'private context', 'private-native-id', 'private-memory-token', 'private-conflict-text', 'private-conflict-signature']) assert(!JSON.stringify(next).includes(privateValue))
  const invalid = (extra: Record<string, unknown>) => snapshot({ scheduler: { jobs: [], scope_jobs: [], unanswered: [], context: { ...context, ...extra } } })
  for (const extra of [{ stage: 'invented' }, { stable_fingerprint: 'invalid' }, { inputs: [{ ...context.inputs[0], stage: 'read' }] }, { session_status: { resumable: 'yes', pending_generation: false } }, { coverage: { ...context.coverage, bot_indexes_omitted: { skills: -1 } } }]) assert.throws(() => invalid(extra))
  for (const hold_reason of ['provider_serial', 'task_limit', 'machine_slot', 'pending_check', 'backend_config_pending', 'attachment_preparation', 'earlier_input', 'resource_conflict', 'start_retry', 'budget_exhausted']) {
    assert.equal(snapshot({ scheduler: { jobs: [{ scope: mainScope, trigger: 'a', state: 'queued', hold_reason }], scope_jobs: [], unanswered: [] } }).scheduler?.jobs[0].hold_reason, hold_reason)
  }
})

test('a task coordination queue stays separate from its shared work state', () => {
  const [task] = records({ works: [work('task', { kind: 'task', state: 'running', coordination_job: { conversation_id: 'chat', kind: 'agent_task', scope: { kind: 'task', work_id: 'task' }, trigger: 'task:task', state: 'queued', sequence: 1, lane: 'task', source_node: 'gateway', owner: 'gateway', message_id: null, reply_message_id: 'reply', hold_reason: 'machine_slot', native_token: 'private-task-token' } })] }).works
  assert.equal(task.state, 'running')
  assert.equal(task.coordination_job?.state, 'queued')
  assert.equal(task.coordination_job?.hold_reason, 'machine_slot')
  assert(!JSON.stringify(task).includes('private-task-token'))
})

test('unverified provider readiness is preserved without claiming setup is required', () => {
  const nodes = parseNodes({ nodes: [{ device_id: 'node', name: '', online: true, local: true, revoked: false, capabilities: { manager: 'codex', manager_state: 'unverified', relay: false, roots: [] } }] })
  assert.equal(botReadiness(nodes[0]), 'unverified')
})



test("a work waits for confirmation only once its device cannot report it", () => {
  const node = (online: boolean, codex_connected?: boolean): NodeInfo[] => [{ device_id: "worker", name: "", local: false, online, revoked: false, capabilities: { manager: null, manager_state: null, relay: false, roots: [], codex_connected } }]
  const running = records({ works: [work("w1")] }).works[0]
  assert.equal(confirmReason(running, []), null, "an unknown device is not judged")
  assert.equal(confirmReason(running, node(true, true)), null)
  assert.equal(confirmReason(running, node(false)), "offline")
  assert.equal(confirmReason(running, node(true, false)), "disconnected")
  assert.equal(confirmReason({ ...running, kind: "task" }, node(true, false)), null, "a task does not need the App Server")
  assert.equal(confirmReason({ ...running, state: "unverified", outcome: "unverified" }, node(true, true)), "unverified")
  const open = parseOpenWorks({ works: [{ ...work("w1"), conversation_id: "chat" }] })
  assert.deepEqual(workChecks(open, node(false)).map((item) => item.kind === "work" && [item.check_id, item.conversation_id, item.reason]), [["work:w1", "chat", "offline"]])
})

test("pending check copy names the device and a short cause", () => {
  assert.equal(confirmText({ reason: "offline", detail: "" }, "Mac"), "Mac 离线")
  assert.equal(confirmText({ reason: "disconnected", detail: "" }, "Mac"), "Mac 上的 Codex 断开")
  assert.equal(confirmText({ reason: "unverified", detail: "设备已移除" }, "Mac"), "Mac 已移除")
  assert.equal(confirmText({ reason: "unverified", detail: "restarted mid-turn" }, "Mac"), "设备重启了")
  assert.equal(confirmText({ reason: "unverified", detail: "stream closed" }, "Mac"), "连接断了")
  assert.equal(confirmText({ reason: "unverified", detail: "unknown" }, "Mac"), "结果没法自动确认")
})

test('recent records notice names the disconnected and unread-first-pass cases', () => {
  assert.equal(recentRecordsNotice(false, false), '连接已断开，显示最近记录；当前状态未知。')
  assert.equal(recentRecordsNotice(false, true), '连接已断开，显示最近记录；当前状态未知。')
  assert.equal(recentRecordsNotice(true, false), '当前连接尚未完成首读，显示已知记录。')
  assert.equal(recentRecordsNotice(true, true), null)
})

test('queue-main-text copy names attachment, new-task and other-target refusals', () => {
  assert.equal(queueMainTextRefusal({ hasFiles: true, intent: 'new_task', otherTarget: true }), queueMainTextCopy.attachments)
  assert.equal(queueMainTextRefusal({ intent: 'new_task', otherTarget: true }), queueMainTextCopy.newTask)
  assert.equal(queueMainTextRefusal({ otherTarget: true }), queueMainTextCopy.otherTarget)
  assert.equal(queueMainTextRefusal({ intent: 'continue' }), null)
  assert.equal(queueMainTextPlaceholder('offline'), queueMainTextCopy.offlinePlaceholder)
  assert.equal(queueMainTextPlaceholder('syncing'), queueMainTextCopy.syncingPlaceholder)
})

test('work, conversation and memory leftover copy stay canonical', () => {
  assert.equal(workCopy.queryTaskFirst, '尚未读到所属任务，请先查询任务。')
  assert.equal(workCopy.checkBeforeContinue, '先让 Bot 查结果，再继续。')
  assert.equal(workCopy.cannotSupplement, '这个工作当前不能接收补充。')
  assert.equal(workCopy.unknownRecent, '当前状态未知，显示最近记录')
  assert.equal(workCopy.offlineUnknown, '工作状态未知，连接后再读取')
  assert.equal(workCopy.reading, '正在读取工作')
  assert.equal(workCopy.planSummary(3), '最近步骤摘要 · 3')
  assert.equal(followUpRequest('retry', { title: '', prompt: '修构建', result_text: '' }), `${followUpCopy.retry.ask('这项工作')}\n\n原交代：\n修构建`)
  assert.equal(followUpRequest('check', { title: '发布', prompt: '发官网', result_text: '已改首页' }), `${followUpCopy.check.ask('发布')}\n\n原交代：\n发官网\n\n上次已有输出：\n已改首页`)
  assert.equal(attachmentCountLabel(2), '2 个附件')
  assert.equal(composerCopy.message, '给 Bot 发消息')
  assert.equal(composerAttachLabel(0), '添加附件')
  assert.equal(composerAttachLabel(3), '添加附件，已选 3 个')
  assert.notEqual(composerCopy.attach, queueMainTextCopy.attachments)
  assert.equal(conversationCopy.noBots, '还没有 Bot')
  assert.equal(conversationCopy.noMessages, '还没有消息')
  assert.equal(workCopy.originalPromptLabel, '交代的原文')
  assert.equal(unreadCountLabel(4), '4 条未读')
  assert.equal(contextCopy.botIdentity, 'Bot 身份')
  assert.equal(workStopLabel(0), '停止任务')
  assert.equal(workStopLabel(2), '一起停止 3 个任务')
  assert.deepEqual(workComposerCopy('continue', ''), { label: '补充给 这个工作', send: '补充这个工作' })
  assert.deepEqual(workComposerCopy('new_task', '修复构建'), { label: '发送为新任务', send: '发送为新任务' })
  assert.equal(conversationCopy.unreadRoundResult, '尚未读取到本轮的结果正文或问题；执行记录不代表结果已验收。')
  assert.equal(conversationCopy.draftSavingSwitch, '草稿正在保存，完成后再切换目标。')
  assert.equal(conversationCopy.activity, '动态')
  assert.equal(activityTriggerLabel(2, 1), '动态，2 项要处理')
  assert.equal(activityTriggerLabel(0, 3), '动态，3 项进行中')
  assert.equal(activityTriggerLabel(0, 0), '动态')
  assert.equal(ownerAwayTitle('客厅电脑'), '客厅电脑 离线，对话在等它')
  assert.equal(memoryMissingCopy, '当前记忆已删除或这台设备尚无记录。')
  assert.equal(memoryPreferenceCopy.save, '确认保存偏好')
  assert.equal(memoryPreferenceCopy.missing, '已删除或尚无记录')
  assert.equal(memoryPreferenceCopy.currentVersion(null), '当前版本：已删除或尚无记录')
  assert.notEqual(memoryPreferenceCopy.save, memoryControlCopy.save)
  assert.notEqual(memoryPreferenceCopy.missing, memoryMissingCopy)
  assert.equal(memoryContinueFromCurrent, '按当前版本继续编辑')
  assert.equal(contextStageMissing, '当前记录未提供编译或发送状态。')
  assert.equal(reportProblemCopy.what, '遇到了什么问题')
  assert.equal(reportProblemCopy.attachSession, '附带当前会话')
  assert.equal(reportProblemCopy.attachNamedSession('值班'), '附带会话「值班」')
  assert.equal(reportProblemCopy.sendWhenOnline, '连上后就能发送。')
  assert.equal(activityCopy.reconcilingTitle, '这次回复的结果待确认')
  assert.equal(activityCopy.refresh, '再查一次')
  assert.equal(activityCopy.editDeferred, '编辑稍后输入')
  assert.equal(activityCopy.supplementNote, '补充说明（可选）')
  assert.equal(workFollowUpActionLabel({ unknown: true, next: followUp('failed', true), hasTaskTarget: false, state: 'failed' }), '让 Bot 查结果')
  assert.equal(workFollowUpActionLabel({ unknown: false, next: followUp('failed', false), hasTaskTarget: true, state: 'failed' }), followUpActionCopy.continueTask)
  assert.equal(workFollowUpActionLabel({ unknown: false, next: followUp('interrupted', false), hasTaskTarget: false, state: 'interrupted' }), followUpActionCopy.resumeAsNew)
  assert.equal(workFollowUpActionLabel({ unknown: false, next: followUp('failed', false), hasTaskTarget: false, state: 'failed' }), followUpActionCopy.retryAsNew)
})

test('session carryover and memory conflict copy stay canonical', () => {
  assert.equal(sessionConfigCarryoverCopy(true), '配置已更新，当前回合继续使用原配置，下一轮生效。')
  assert.equal(sessionConfigCarryoverCopy(false), '配置变更从下一轮生效，当前回合按启动时的配置继续。')
  const conflict = { memory_id: 'm1', expected_revision: '', actual_revision: 'r2', expected_epoch: 1, actual_epoch: 2 }
  assert.equal(memoryConflictRevisionLine(conflict), '预期 尚无版本 · 当前 r2')
  assert.equal(memoryConflictRecordLine(conflict), '记忆 m1 · 预期 尚无版本 · 当前 r2')
  assert.equal(memoryConflictEpochLine(conflict), '记忆 m1 · 数据版本 1 / 2')
  assert.equal(memoryConflictRevisionLine({ expected_revision: 'r1', actual_revision: '' }), '预期 r1 · 当前 已移除')
  assert.equal(memoryControlCopy.resolving, '正在查明结果…')
  assert.equal(memoryControlCopy.save, '保存记忆')
  assert.equal(memorySavedLabel(1), '查看已保存记忆 · 1')
  assert.equal(memoryConflictCountLabel(2), '查看记忆冲突 · 2')
  assert.equal(memorySyncConflictCountLabel(4, true), '查看同步冲突 · 4+')
  assert.equal(memorySyncConflictCountLabel(1, false), '查看同步冲突 · 1')
  assert.equal(openBackgroundWorkLabel(2), '2 项后台工作未结束')
  assert.equal(remoteMemoryConflictLabel(3), '负责设备的记忆冲突 · 3')
  assert.equal(memoryEntryMetaLine({ origin: 'user', user_controlled: true, essential: true }), '你记录 · 由你维护，受保护 · 优先带入上下文')
  assert.equal(memoryEntryMetaLine({ origin: 'agent', user_controlled: false, essential: false }), 'Bot 记录 · Bot 可更新 · 按需读取')
  assert.equal(contextCopy.nativeSession, 'Bot 自身会话')
  assert.equal(contextCopy.roundDetails, '本轮上下文详情')
  assert.equal(contextCopy.backgroundWorkUnprovided, '后台工作状态未提供')
  assert.equal(collaborationCopy.externalSessions, 'Bot 关注的外部会话')
  assert.equal(collaborationCopy.botMessages, 'Bot 协作消息')
  assert.equal(collaborationCopy.backgroundHistory(1), '后台工作历史 · 1')
  assert.equal(workCopy.historySource, '来源：共享历史中的工作记录。完整执行历史未提供。')
  assert.equal(workCopy.reread, '重新读取工作')
  assert.notEqual(workCopy.reread, workCopy.reading)
  assert.equal(workCopy.missingCoordination, '执行设备尚未提供这个任务的协调回合观察。')
  assert.equal(workCopy.queueNote, '这里显示 Bot 的准备和排队情况，任务结果仍以上面的共享记录为准。')
  assert.equal(workCopy.coordinationRound, '协调回合')
  assert.equal(workCopy.existingOutput, '已有输出')
  assert.equal(workCopy.originalError, '原始错误')
  assert.equal(workCopy.taskId, '任务编号')
  assert.equal(contextCopy.roundSources, '本轮来源和补充归属')
  assert.equal(contextCopy.roundScope('项目 Bot'), '当前范围为 项目 Bot 的主聊天。任务、频道与例行任务使用各自的执行上下文。')
  assert.equal(contextCopy.syncedCiteNote, '已同步的消息和持久记忆，只有进入本轮来源记录才显示为引用。')
  assert.equal(contextCopy.unknownTarget, '目标状态未知，显示最近的上下文记录。')
  assert.notEqual(contextCopy.unknownTarget, workCopy.unknownRecent)
  assert.equal(contextCopy.compileMissing, '本轮编译与省略记录尚未提供。')
  assert.equal(contextCopy.otherContent, '其他内容')
  assert.equal(contextCopy.otherIndex, '其他索引')
  assert.equal(contextCopy.questionsAndChecks, '问题和检查')
  assert.equal(contextCopy.responsibleDevice, '负责设备')
  assert.equal(contextCopy.backgroundWork, '后台工作')
  assert.notEqual(contextCopy.backgroundWork, contextCopy.backgroundWorkUnprovided)
  assert.equal(collaborationCopy.sentOnly, '这里只记录了发出的消息，对方是否收到或回复尚不清楚。')
  assert.equal(collaborationCopy.unrecordedProject, '未记录项目')
  assert.equal(collaborationCopy.recentStatusNote, '显示最近状态，不代表实际执行顺序。其他设备可能只显示近期部分记录。')
  assert.equal(workCopy.askedHeading, '交代的事')
  assert.notEqual(workCopy.askedHeading, workCopy.originalPromptLabel)
  assert.equal(workCopy.stopTogetherHeading, '会一起停止')
  assert.equal(conversationCopy.backToMain, '改回主聊天')
  assert.equal(conversationCopy.failedReply, '没能回复')
  assert.equal(conversationCopy.recentChanges, '最近改动')
  assert.equal(conversationCopy.runtimeInfo, '运行信息')
  assert.equal(activityCopy.saveEdit, '保存输入修改')
  assert.equal(activityCopy.abandonEdit, '放弃编辑')
  assert.equal(activityCopy.handleNow, '现在处理')
  assert.equal(activityCopy.editInput, '编辑输入')
  assert.notEqual(activityCopy.editInput, activityCopy.editDeferred)
  assert.equal(activityCopy.cancelDeferred, '取消稍后输入')
  assert.equal(conversationCopy.routineRecord, '原例行记录')
  assert.equal(conversationCopy.routineExecution, '原例行执行记录')
  assert.notEqual(conversationCopy.routineExecution, conversationCopy.routineRecord)
  assert.equal(conversationCopy.relocateRecord, '重新定位原记录')
  assert.equal(conversationCopy.rereadRecord, '重新读取原记录')
  assert.notEqual(conversationCopy.rereadRecord, conversationCopy.relocateRecord)
  assert.notEqual(conversationCopy.rereadRecord, workCopy.reread)
  assert.equal(memoryControlCopy.ownerObservation, '待提交和提交冲突来自负责设备最近的观察。Bot 待提交记忆只在本轮成功后保存。由你维护的记忆始终受保护。省略的记忆仍可按需读取。')
  assert.equal(memoryControlCopy.editLimit, '最多 500 个字符。保存后由你维护，Bot 不会自动覆盖或恢复已删除的记忆。')
  assert.notEqual(memoryControlCopy.editLimit, memoryPreferenceCopy.note)
  assert.equal(memoryControlCopy.deleteWarning, '删除后 Bot 不会自动恢复这条记忆。')
  assert.equal(memoryControlCopy.confirmDelete, '确认删除记忆')
  assert.notEqual(memoryControlCopy.confirmDelete, memoryControlCopy.save)
  assert.equal(memoryControlCopy.keep, '保留记忆')
  assert.equal(memoryControlCopy.syncConflictNote, '同步冲突记录共享历史中的其他分支，不代表未保存草稿或本轮待办。')
  assert.equal(memoryControlCopy.noSyncConflicts, '当前入口未发现同步冲突')
  assert.equal(memoryControlCopy.syncConflictCap, '仅显示前 50 项同步冲突')
  assert.equal(memoryControlCopy.versionLabel, '记忆版本')
  assert.equal(memoryControlCopy.add, '新增记忆')
  assert.notEqual(memoryControlCopy.add, memoryControlCopy.edit)
  assert.equal(memoryControlCopy.delete, '删除记忆')
  assert.notEqual(memoryControlCopy.delete, memoryControlCopy.confirmDelete)
  assert.equal(memoryControlCopy.cancel, '取消编辑')
  assert.equal(memoryControlCopy.field, '记忆内容')
  assert.equal(memoryControlCopy.draftKept, '草稿已保留，重试会先查明原操作结果。')
  assert.notEqual(memoryControlCopy.draftKept, memoryPreferenceCopy.draftKept)
  assert.equal(memoryVersionLine({ epoch: 1, control_revision: 1, revision: 'rev' }), '数据版本 1 · 维护版本 1 · rev')
  assert.equal(memorySourceEventLine('evt'), '来源事件 evt')
  assert.equal(collaborationCopy.otherBotOmitted(3), '另有 3 条发往其他 Bot 的消息未列出：较早的，或不确定由当前主聊天发出。')
  assert.equal(activityCopy.confirmStopped, '确认已停止')
  assert.equal(reportProblemCopy.attachErrorRef, '附带错误编号')
  assert.equal(reportProblemCopy.attachErrorRefLabel('ab12'), '附带错误编号 #ab12')
  assert.notEqual(reportProblemCopy.attachErrorRef, reportProblemCopy.attachSession)
  assert.equal(contextCopy.searchLoadedHistory, '搜索这个 Bot 已加载的历史')
  assert.equal(contextCopy.searchPlaceholder, '输入关键词')
  assert.equal(contextCopy.loadedMainMessages('项目 Bot', 4), '范围为 项目 Bot 当前已加载的 4 条主聊天消息。')
  assert.equal(contextCopy.roundHeading, '本轮上下文')
  assert.notEqual(contextCopy.roundHeading, contextCopy.roundDetails)
  assert.equal(contextCopy.waitingAnswer, '等待回答')
  assert.equal(contextCopy.statusUnknown, '当前状态未知')
  assert.notEqual(contextCopy.statusUnknown, workCopy.unknownRecent)
  assert.equal(contextGenerationInvalidated('provider_changed'), 'AI 产品已切换，本代次使用新的上下文。')
  assert.equal(contextBytesLine(12, 34), '稳定内容 12 字节 · 本轮内容 34 字节')
  assert.equal(contextStableFingerprintLine('abc'), '稳定指纹 abc')
  assert.equal(contextDynamicFingerprintLine('def'), '本轮指纹 def')
})



test("works one offline device holds wait on one card; an unverified one keeps its own", () => {
  const nodes: NodeInfo[] = [
    { device_id: "worker", name: "", local: false, online: false, revoked: false, capabilities: { manager: null, manager_state: null, relay: false, roots: [] } },
    { device_id: "mac", name: "", local: false, online: true, revoked: false, capabilities: { manager: null, manager_state: null, relay: false, roots: [], codex_connected: false } },
  ]
  const open = parseOpenWorks({ works: [
    work("w1"), work("w2", { state: "unverified", outcome: "unverified" }), work("w3", { target_node: "mac" }), work("w4"), work("w5", { target_node: "mac" }),
  ].map((item) => ({ ...item, conversation_id: "chat" })) })
  const checks = workChecks(open, nodes)
  assert.deepEqual(checks.map((item) => [item.check_id, item.kind === "device" ? item.works.map((one) => one.work_id) : item.kind]), [
    ["device:worker:offline", ["w1", "w4"]], ["work:w2", "work"], ["device:mac:disconnected", ["w3", "w5"]],
  ])
})

test("a change the Node cannot map reloads only its conversation", () => {
  assert.deepEqual(parseChanged({ type: "changed", conversation_id: "chat" }), { type: "invalidate", conversation_id: "chat" })
  assert.deepEqual(parseChanged(undefined), { type: "invalidate" })
})
