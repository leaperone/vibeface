import { completeHistory } from './history-fixture.ts'
import assert from "node:assert/strict"
import type { SessionScope } from './types.ts'
import test from "node:test"
import { parseChanged } from "../lib/progress.ts"
import { parsePrincipal, text } from "../lib/node.ts"
import { confirmText, taskAgent } from "./labels.ts"
import { botReadiness, confirmReason, parseConversation, parseNodes, parseNotifications, parseOpenWorks, parseQuestions, parseRecords, parseScopeContext, parseWorkDetail, parseWorkspaceHistory, parseWorkspaceState, workChecks } from "./model.ts"
import { answerBody } from './questions.ts'
import { mergeConversation, mergeWorkspaceState } from "./records.ts"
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

test('channel and task merges compare against all loaded revisions and preserve duplicate positions', () => {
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
  const merged = mergeWorkspaceState(current, changed)
  const expected = [
    ['keep', 2, 'untouched'], ['duplicate', 5, 'first-accepted'], ['duplicate', 5, 'first-accepted'],
    ['stale', 2, 'stale-low'], ['stale', 7, 'stale-high'], ['new', 9, 'new-first'], ['new', 1, 'new-second'],
  ]
  assert.deepEqual(merged.channels.map((item) => [item.channel_id, item.revision, item.title]), expected)
  assert.deepEqual(merged.tasks.map((item) => [item.task_id, item.revision, item.title]), expected)
  assert.deepEqual(current.tasks.map((item) => item.title), ['untouched', 'old-high', 'old-low', 'stale-low', 'stale-high'])
  assert.deepEqual(mergeWorkspaceState(merged, snapshot([])), merged, 'omitted rows, including cancelled tasks, are retained')
  assert.deepEqual(mergeWorkspaceState(null, changed).channels.map((item) => item.title), ['rejected', 'first-accepted', 'later-accepted', 'new-first', 'new-second', 'also-rejected'])
})

test('assignments and queued inputs replace every existing duplicate with the first incoming row', () => {
  const snapshot = (rows: { id: string; label: string; cancelled: boolean }[]) => parseWorkspaceState({
    channels: [], tasks: [], coverage: { limit: 20, truncated: false },
    assignments: rows.map(({ id, label }) => ({ assignment_id: id, task_id: 'task', started_revision: 1, bot_id: 'bot', execution_node: 'node', bot_owner_epoch: 1, basis: {}, resource_roots: [], automatic: false, state: 'stopped', event_hash: label, created_at_ms: 1 })),
    inputs: rows.map(({ id, label, cancelled }) => ({ input: { message_id: id, target: { kind: 'task', task_id: 'task' }, intent: 'continue', sequence: 1, text: label, report_results: true }, conversation_id: 'chat', source_event: label, control_event: label, effective_order: 1, deferred: false, cancelled })),
  })
  const current = snapshot([{ id: 'same', label: 'old-first', cancelled: false }, { id: 'keep', label: 'untouched', cancelled: false }, { id: 'same', label: 'old-last', cancelled: false }])
  const changed = snapshot([{ id: 'new', label: 'new-first', cancelled: false }, { id: 'same', label: 'first-update', cancelled: true }, { id: 'new', label: 'new-last', cancelled: true }, { id: 'same', label: 'ignored-update', cancelled: false }])
  const merged = mergeWorkspaceState(current, changed)
  assert.deepEqual(merged.assignments.map((item) => [item.assignment_id, item.event_hash]), [
    ['same', 'first-update'], ['keep', 'untouched'], ['same', 'first-update'], ['new', 'new-first'], ['new', 'new-last'],
  ])
  assert.deepEqual(merged.inputs.map((item) => [item.input.message_id, item.input.text, item.cancelled]), [
    ['same', 'first-update', true], ['keep', 'untouched', false], ['same', 'first-update', true], ['new', 'new-first', false], ['new', 'new-last', true],
  ])
  assert.deepEqual(mergeWorkspaceState(merged, snapshot([])), merged)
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
