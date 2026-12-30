import assert from 'node:assert/strict'
import test from 'node:test'
import type { BotProfile, BotThread } from '@vibeface/client/bots.ts'
import { PhoneHistory } from '@vibeface/client/bot-history.ts'
import { diagnosticSummary, prepareConnectionDiagnosis } from '../features/bots/connection-diagnostics.ts'

const botA: BotProfile = {
  bot_id: 'bot-a',
  name: '工作助手',
  agent: 'codex',
  revision: 'r1',
  revision_order: '1',
  instructions: '保持简洁',
  project: 'workspace',
  memory: '',
  cwd: '/private/secret-path',
  call_ref: 'create-a',
  updated_at_ms: 200,
}

const botB: BotProfile = {
  ...botA,
  bot_id: 'bot-b',
  name: '日常助手',
  call_ref: 'create-b',
  updated_at_ms: 100,
}

const threadA: BotThread = {
  bot: botA,
  messages: [{ message_id: 'm1', role: 'assistant', content: '你好', created_at_ms: 200, proposals: [] }],
}

const model = { apiBaseUrl: 'https://api.example.invalid/v1', apiModel: 'test-model' }

function createFixture() {
  const map = new Map<string, string>()
  const storage = {
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      map.set(key, value)
    },
  }
  const reopen = (network = 'net-1', device = 'dev-1') => new PhoneHistory(storage, network, device)
  return { storage, map, reopen }
}

test('diagnosis selects only safe facts and never sends a message or overwrites a draft', () => {
  const summary = diagnosticSummary({
    network: 'Wi-Fi', connection: { path: 'relay', retryAt: 15_000 }, queued: 2, now: 10_000,
    link: { kind: 'offline', attempt: 3, retryInMs: 5000, reason: 'failed to connect to private-host with private-identifier' },
  })
  assert.match(summary, /Wi-Fi.*其他设备转发.*3 次.*第 2 位.*5 秒/)
  assert.doesNotMatch(summary, /private|failed/)
  const { reopen } = createFixture()
  const history = reopen()
  assert.equal(prepareConnectionDiagnosis(history, summary).kind, 'advice')
  history.remember([botA, botB], threadA)
  assert.equal(prepareConnectionDiagnosis(history, summary).kind, 'advice')
  assert.equal(history.view(botA.bot_id).model, undefined)
  history.choose(botB.bot_id, model, 'auto')
  assert.equal(prepareConnectionDiagnosis(history, summary, botA.bot_id).kind, 'advice')
  assert.deepEqual(prepareConnectionDiagnosis(history, summary), { kind: 'draft', botId: botB.bot_id })
  const view = reopen().view(botB.bot_id)
  assert.ok(view.draft.includes(summary))
  assert.deepEqual(view.draftTarget, { kind: 'phone', ...model })
  assert.equal(view.pending, 0)
  assert.equal(view.busy, false)
  assert.equal(reopen('other').view(botB.bot_id).draft, '')
  assert.equal(reopen('net-1', 'another').view(botB.bot_id).draft, '')
  assert.equal(prepareConnectionDiagnosis(history, 'other').kind, 'advice')
  assert.equal(reopen().view(botB.bot_id).draft, view.draft)
  assert.equal(history.view(botA.bot_id).draft, '')
})
