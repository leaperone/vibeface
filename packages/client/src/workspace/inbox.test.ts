import assert from 'node:assert/strict'
import test from 'node:test'
import { availability, canSetProviderEnvironment, parseNodeSettings, probeIssueText, summaryReadiness, type JoinRequest, type ProviderStatus } from '../lib/node.ts'
import { openJoins } from './inbox.ts'
import { chatTaskState, deviceForm, deviceOnline, entryLabel, externalSessionLabels, externalSessionStatus, fixOnDevice, formName, parseSummarySteps, promptSummary, schedulerStatus, shownState, staleTaskLabel, summaryStepLabels, taskLabel, taskStale } from './labels.ts'
import { isMainNotification, type NodeInfo, type WorkCard, type WorkRecord } from './types.ts'
import { parseNotifications } from './model.ts'

const join = (status: JoinRequest['status']): JoinRequest => ({
  join_id: status, status, network_id: 'n', invite_id: 'i', device_id: 'phone', kind: 'client', name: '我的手机', commit: 'c',
  admin_id: null, admin_nonce: null, joiner_nonce: null, reason: null, expires_at_ms: 1,
})
const unready: NodeInfo = { device_id: 'mac', name: 'Mac', local: true, online: true, revoked: false, capabilities: { manager: 'codex', manager_state: 'needs_setup', relay: false, roots: [] } }

test('only a manager sees pending and confirming join requests', () => {
  const joins = [join('pending'), join('confirming'), join('joined')]
  assert.deepEqual(openJoins({ ready: { principal: { can_manage: true } }, joins }).map((item) => item.status), ['pending', 'confirming'])
  assert.deepEqual(openJoins({ ready: { principal: { can_manage: false } }, joins }), [])
  assert.deepEqual(openJoins({ ready: null, joins }), [])
})

test('Main acknowledgements require an exact BotMain notification target', () => {
  const note = { notification_id: 'note', conversation_id: 'c', kind: 'message', text: '更新' }
  const notes = parseNotifications({ notifications: [{ ...note, target: { kind: 'bot_main', bot_id: 'b' } }, { ...note, target: { kind: 'bot_main', bot_id: 'other' } }, { ...note, target: { kind: 'task', task_id: 'task' } }, note] })
  assert.deepEqual(notes.map((item) => isMainNotification(item, 'b')), [true, false, false, false])
  assert.equal(isMainNotification(notes[0], undefined), false)
  assert.deepEqual(notes[2].target, { kind: 'task', task_id: 'task' })
})

test('a phone asking to join reads as a phone, and only a node has an online state', () => {
  assert.equal(formName[deviceForm('client', join('pending').name)], '手机')
  assert.equal(formName[deviceForm('client', 'Chrome')], '浏览器')
  assert.equal(formName[deviceForm('client', '我的 iPad')], '平板')
  assert.equal(formName[deviceForm('node', '我的手机')], '节点')
  assert.equal(deviceOnline('client', undefined, false, true), undefined, 'no device knows whether a browser on another connection is open')
  assert.equal(deviceOnline('client', undefined, false, true, true), true, 'the browser in hand is online while connected')
  assert.equal(deviceOnline('client', undefined, false, false, true), false)
  assert.equal(deviceOnline('node', { online: false }, true, true), false)
  assert.equal(deviceOnline('node', undefined, true, true), true, 'the connected computer is online before the device list arrives')
  assert.equal(deviceOnline('node', { online: true }, true, false), false, 'the computer this device lost reads offline, not its last report')
  assert.equal(deviceOnline('node', { online: true }, false, false), undefined, 'another computer is unknown while this device is offline')
})

test('a task done itself waits on a child still running, down the chain, and only then', () => {
  const work = (work_id: string, extra: Partial<WorkCard> = {}): WorkCard => ({ work_id, target_node: 'mac', cwd: '/w', title: work_id, state: 'finished', summary: '', outcome: 'completed', failure_reason: null, ...extra })
  const parent = work('p')
  assert.equal(chatTaskState(parent, [parent]), 'completed')
  assert.equal(chatTaskState(parent, [parent, work('c', { parent: 'p', state: 'running', outcome: null })]), 'awaiting_children')
  assert.equal(taskLabel('awaiting_children'), '等子任务')
  assert.equal(chatTaskState(parent, [parent, work('c', { parent: 'p' }), work('g', { parent: 'c', state: 'accepted', outcome: null })]), 'awaiting_children', 'a grandchild still running holds it too')
  assert.equal(chatTaskState(parent, [parent, work('c', { parent: 'p' })]), 'completed', 'finished children do not')
  assert.equal(chatTaskState(work('f', { outcome: 'failed' }), [work('c', { parent: 'f', state: 'running', outcome: null })]), 'failed', 'a failure still reads as one')
  const loop = [work('a', { parent: 'b' }), work('b', { parent: 'a' }), work('c', { parent: 'b', state: 'running', outcome: null })]
  assert.deepEqual(loop.map((item) => chatTaskState(item, loop)), ['awaiting_children', 'awaiting_children', 'running'], 'a parent loop ends and still finds the running child')
  const linear = (item: WorkCard, works: readonly WorkCard[]) => {
    const state = item.outcome ?? item.state
    if (state !== 'completed') return state
    const seen = new Set([item.work_id])
    const open = (id: string): boolean => works.some((child) => {
      if (child.parent !== id || seen.has(child.work_id)) return false
      seen.add(child.work_id)
      const shown = child.outcome ?? child.state
      return ['accepted', 'running'].includes(shown) || open(child.work_id)
    })
    return open(item.work_id) ? 'awaiting_children' : state
  }
  let seed = 11
  const next = (limit: number) => (seed = seed * 48271 % 2147483647) % limit
  for (let round = 0; round < 100; round += 1) {
    const works = Array.from({ length: 1 + next(10) }, (_, index) => next(3) ? work(`w${next(8)}`, { parent: next(4) ? `w${next(8)}` : null, ...(next(3) ? {} : { state: 'running', outcome: null }) }) : work(`w${index}`))
    assert.deepEqual(works.map((item) => chatTaskState(item, works)), works.map((item) => linear(item, works)))
  }
})

test('the device to fix a refused task is chosen by its kind, not its words', () => {
  assert.equal(fixOnDevice({ failure: 'no_bot' }), true)
  assert.equal(fixOnDevice({ failure: 'quota' }), false)
  assert.equal(fixOnDevice({}), false)
})

test('the capsule names the computer from the directory once it lists it, not by the name it had before joining', () => {
  const directory = { members: [{ device_id: 'b', kind: 'node' as const, name: '工作电脑', manage: false }] }
  assert.equal(entryLabel({ joined: true, directory, entryId: 'b', ownName: '我的 Mac', address: 'http://127.0.0.1:1' }), '工作电脑')
  assert.equal(entryLabel({ joined: true, directory: null, entryId: 'b', ownName: '我的 Mac', address: 'http://127.0.0.1:1' }), null)
  assert.equal(entryLabel({ joined: false, directory: null, entryId: 'b', ownName: '我的 Mac', address: 'http://127.0.0.1:1' }), '我的 Mac')
})

test('an installed provider remains unverified until the device confirms readiness', () => {
  type Status = Pick<ProviderStatus, 'app_server' | 'installed' | 'roles' | 'readiness' | 'execution_readiness'>
  const unverified: ProviderStatus['readiness'] = { state: 'unverified', issue: { stage: 'model_list', code: 'model_unverified' } }
  const provider = (extra: Partial<Status> = {}): Status => ({ app_server: null, installed: true, roles: ['agent'], readiness: unverified, execution_readiness: unverified, ...extra })
  assert.equal(availability(provider()), 'unverified')
  assert.equal(availability(provider({ installed: false })), 'missing')
  assert.equal(availability(provider({ readiness: { state: 'needs_setup', issue: { stage: 'authentication', code: 'sign_in_required' } } })), 'needs_setup')
  assert.equal(availability(provider({ readiness: { state: 'ready' } })), 'ready')
  assert.equal(availability(provider({ readiness: { state: 'starting' } })), 'starting')
  const roles: ProviderStatus['roles'][] = [['execution'], ['agent', 'execution'], ['execution', 'agent'], ['agent'], []]
  for (const role of roles) {
    const executionOnly = role.length === 1 && role[0] === 'execution'
    const status = provider({ roles: role, readiness: { state: 'ready' } })
    assert.equal(summaryReadiness(status), executionOnly ? status.execution_readiness : status.readiness)
    assert.equal(availability(status), executionOnly ? 'unverified' : 'ready')
    assert.equal(availability(provider({ roles: role, execution_readiness: { state: 'ready' } })), executionOnly ? 'ready' : 'unverified')
    assert.equal(availability(provider({ roles: role, installed: false, readiness: { state: 'ready' }, execution_readiness: { state: 'ready' } })), 'missing')
  }
  const botNeedsSetup = provider({ roles: ['agent', 'execution'], readiness: { state: 'needs_setup', issue: { stage: 'model_list', code: 'model_unavailable' } }, execution_readiness: { state: 'ready' } })
  assert.equal(summaryReadiness(botNeedsSetup), botNeedsSetup.readiness)
  assert.equal(availability(botNeedsSetup), 'needs_setup')
  const system: NonNullable<ProviderStatus['app_server']> = { mode: 'system', socket: '/fixture/codex.sock', link: { state: 'off' } }
  for (const readiness of [unverified, { state: 'ready' }, { state: 'starting' }, botNeedsSetup.readiness] satisfies ProviderStatus['readiness'][]) {
    const status = provider({ app_server: system, installed: false, readiness })
    assert.equal(availability(status), readiness.state, 'a system service does not need a local program')
    assert.equal(availability({ ...status, roles: ['execution'], execution_readiness: readiness }), readiness.state)
    assert.equal(availability({ ...status, app_server: { ...system, mode: 'spawn' } }), 'missing', 'a spawned service still needs its program')
  }
})

test('a provider shows whether it can be used before any use is picked', () => {
  type Status = Pick<ProviderStatus, 'app_server' | 'state' | 'installed' | 'env'>
  const provider = (extra: Partial<Status>): Status => ({ app_server: null, state: 'off', installed: true, env: [], ...extra })
  assert.equal(availability(provider({})), 'unverified')
  assert.equal(availability(provider({ installed: false })), 'missing')
  assert.equal(availability(provider({ env: [{ name: 'FIXTURE_KEY', set: false, inherited: false, required: true }] })), 'needs_setup')
  assert.equal(availability(provider({ env: [{ name: 'FIXTURE_KEY', set: false, inherited: true, required: true }] })), 'unverified')
  assert.equal(availability(provider({ state: 'starting' })), 'starting')
  for (const installed of [false, true]) {
    const system = provider({ installed, app_server: { mode: 'system', socket: '/fixture/codex.sock', link: { state: 'off' } }, env: [{ name: 'FIXTURE_KEY', set: false, inherited: false, required: true }] })
    assert.equal(availability(system), 'unverified', 'an unused system service does not need local launch prerequisites')
    assert.equal(availability({ ...system, state: 'unverified' }), 'unverified')
  }
})

test('Cursor settings accept only the official CLI subscription authentication', () => {
  for (const name of ['CURSOR_API_KEY', 'CURSOR_AUTH_TOKEN', 'AGENT_CLI_CREDENTIAL_STORE']) {
    assert.equal(canSetProviderEnvironment('cursor', name), false)
    assert.equal(canSetProviderEnvironment('codex', name), true, 'other providers keep their environment rules')
  }
  assert.equal(canSetProviderEnvironment('cursor', 'PATH'), true)
  const issue = { stage: 'authentication', code: 'sign_in_required' } as const
  assert.match(probeIssueText('cursor', issue), /CLI 订阅登录/)
  assert.ok(!probeIssueText('cursor', issue).includes('API'))
  assert.match(probeIssueText('codex', issue), /API 密钥/)
})

test('provider observations preserve unknown prerequisites and discard private fields', () => {
  const observed = {
    installed: { status: 'confirmed', evidence: 'binary_discovery' }, launchable: { status: 'confirmed', evidence: 'app_server_handshake' },
    authenticated: { status: 'unknown', evidence: 'authentication_not_observed' }, model_known: { status: 'unknown', evidence: 'model_catalog_not_observed' }, ready: { status: 'unknown', evidence: 'readiness_not_observed' },
  }
  const readiness = { state: 'unverified', issue: { stage: 'authentication', code: 'authentication_unverified' } }
  const provider = { provider: 'codex', authentication_source: 'private_login', roles: ['agent'], supports: ['agent', 'execution'], installed: true, bin: 'codex', app_server: null, setup: null, home: null, sessions: null, env: [], state: 'unverified', issues: [], readiness, endpoint: null, execution_model: '', execution_readiness: readiness, probe: { provider: 'codex', config_id: 'config', checked_at_ms: null, launch: { state: 'unchecked' }, authentication: 'unverified', catalog: { state: 'unavailable', reason: 'catalog_unavailable' }, version: null }, observed }
  const response = { settings: { roots: [], manager: null }, defaults: { workspace: '/project' }, readiness: { manager: readiness, missing: [] }, display_paths: {}, suggested_roots: [], providers: [provider] }
  const parsed = parseNodeSettings({ ...response, providers: [{ ...provider, observed: { ...observed, authenticated: { ...observed.authenticated, native_token: 'private-token' } } }] })
  assert.equal(parsed.providers[0].state, 'unverified')
  assert.deepEqual(parsed.providers[0].observed, observed)
  assert(!JSON.stringify(parsed).includes('private-token'))
  assert.throws(() => parseNodeSettings({ ...response, providers: [{ ...provider, observed: { ...observed, ready: { status: 'ready', evidence: 'readiness_not_observed' } } }] }))
  assert.throws(() => parseNodeSettings({ ...response, providers: [{ ...provider, observed: { ...observed, ready: { status: 'unknown', evidence: 'invented' } } }] }))
})

test('a task page shows a summary of what it was asked and folds the rest', () => {
  assert.deepEqual(promptSummary('修好登录页', '修好登录页'), { summary: '', folded: false }, 'a prompt that is its title adds nothing')
  assert.deepEqual(promptSummary('看看依赖', '检查依赖'), { summary: '看看依赖', folded: false })
  assert.deepEqual(promptSummary('## 目标\n把测试跑通\n细节…', '跑测试'), { summary: '目标', folded: true })
  assert.deepEqual(promptSummary('{"task":"build"}', '构建'), { summary: '', folded: true }, 'machine text only shows under 详细信息')
  const long = promptSummary('很'.repeat(100), '长任务')
  assert.equal(long.summary.length, 80)
  assert.equal(long.folded, true)
  assert.deepEqual(promptSummary('[紧急] 修好登录页', '修登录'), { summary: '[紧急] 修好登录页', folded: false }, 'plain words that open with a bracket still show')
  assert.deepEqual(promptSummary('[1, 2]', '列表'), { summary: '', folded: true }, 'a JSON array is machine text')
  assert.deepEqual(promptSummary('{"step":1}\n{"step":2}', '两步'), { summary: '', folded: true }, 'JSON lines are machine text too')
  const emoji = promptSummary('👨‍👩‍👧'.repeat(100), '一家人')
  assert.equal(emoji.summary, `${'👨‍👩‍👧'.repeat(79)}…`, 'the cut keeps whole emoji')
})

test('only fully marked latest summaries become semantic steps', () => {
  assert.deepEqual(parseSummarySteps('✓ 读记录\n→ 核对结果\n· 等待同步'), [
    { state: 'done', text: '读记录' }, { state: 'current', text: '核对结果' }, { state: 'pending', text: '等待同步' },
  ])
  assert.deepEqual(parseSummarySteps('✓ 完成\r\n·  后续'), [{ state: 'done', text: '完成' }, { state: 'pending', text: '后续' }])
  for (const text of ['', '普通摘要', '✓', '✓ ', '✓   ', '✓没有空格', '✓ 一步\n普通说明', '✓ 一步\n', '→\t一步']) assert.equal(parseSummarySteps(text), null, text)
  assert.deepEqual(summaryStepLabels, { done: '已完成', current: '进行中', pending: '待做' })
  assert.notEqual(summaryStepLabels.done, '做完了')
})

test('scheduler observations distinguish waiting, stopping, publishing, history and unknown states', () => {
  assert.deepEqual(schedulerStatus('queued'), { label: '排队中', group: 'open' })
  assert.deepEqual(schedulerStatus('cancelling'), { label: '停止中', group: 'open' })
  assert.deepEqual(schedulerStatus('publishing'), { label: '回复同步中', group: 'open' })
  assert.deepEqual(schedulerStatus('reconciling'), { label: '正在查询上次回复', group: 'open' })
  assert.equal(schedulerStatus('completed').group, 'history')
  assert.deepEqual(schedulerStatus('future-state'), { label: '状态未知', group: 'unknown' })
})

test('losing the entry makes active tasks stale without claiming every target is offline', () => {
  const work: WorkRecord = {
    dispatcher: 'gateway', call_ref: 'dispatch',
    continues: null, parent: null,
    thread: null, phase: null, dispatched_at_ms: 0, finished_at_ms: null,
    work_id: 'w', trigger: '', target_node: 'mac', cwd: '', title: '', prompt: '', state: 'running', summary: '', outcome: null, result_text: '', failure_reason: null, resolved: { provider: 'codex', model: null } }
  const state = shownState(work, [unready])
  assert.equal(state, 'running', 'the last target report is still online')
  assert.equal(taskStale(state, false), true)
  assert.equal(staleTaskLabel, '状态未知')
  assert.equal(taskStale('completed', false), false)
  assert.equal(externalSessionLabels[externalSessionStatus({ node: 'mac' }, [{ ...unready, revoked: true }])], '设备已撤权')
  assert.equal(externalSessionStatus({ node: 'mac' }, [{ ...unready, online: false }]), 'offline')
  assert.equal(externalSessionStatus({ node: 'other' }, [unready]), 'unknown')
})
