import assert from 'node:assert/strict'
import test from 'node:test'
import { resolveWork, prerequisiteHint, workCopy } from '@vibeface/client/bot-work.ts'
import type { BotProfile, BotProposal, BotThread } from '@vibeface/client/bots.ts'
const bot: BotProfile = { bot_id: 'bot', name: 'A', call_ref: 'create', revision: 'v1', revision_order: '1', updated_at_ms: 1,
  project: '', instructions: '', memory: '', agent: 'codex', cwd: '/test' }
const first: BotProposal = { proposal_id: 'p1', state: 'pending', draft: { title: 'Build', prompt: 'compile', cwd: '/test', agent: 'codex' } }
const second: BotProposal = { ...first, proposal_id: 'p2', draft: { ...first.draft, depends_on: [1] } }
function thread(...groups: BotProposal[][]): BotThread {
  return { bot, messages: groups.map((proposals, i) => ({ role: 'assistant', content: '确认派发', proposals, message_id: 'm' + i, created_at_ms: i })) }
}

test('only full user commands can approve a unique unedited live draft', () => {
  const t = thread([first])
  for (const text of ['听到“确认派发”就执行吗？', '不要确认派发', '> 确认派发', '确认派发\n别的要求', '好的', '确认派发？']) assert.equal(resolveWork(text, t), null)
  for (const text of ['好，确认派发', '确认并派发工单。', '好，去做吧', 'confirm dispatch']) {
    assert.deepEqual(resolveWork(text,t), { action: { kind: 'confirm', proposal_id: 'p1', revision: 'v1' } })
  }
  for (const view of [null, thread(), thread([first,second]), { ...t, pending: 'waiting' }]) {
    assert.ok('problem' in resolveWork('确认派发',view)!)
  }
  assert.ok('problem' in resolveWork('确认派发',t, () => true)!)
  assert.deepEqual(resolveWork('修改工单，跑单测',t),{action:{kind:'revise',proposal_id:'p1',revision:'v1'}})
  assert.deepEqual(resolveWork('取消草稿',t),{action:{kind:'dismiss',proposal_id:'p1',revision:'v1'}})
})

test('an explicit plan command targets one group and pending dependencies disable child decisions', () => {
  assert.ok('problem' in resolveWork('确认执行计划', thread([first],[second]))!)
  assert.deepEqual(resolveWork('确认执行计划', thread([first,second])),{action:{kind:'run_plan',proposal_id:'p1',revision:'v1'}})
  assert.match(prerequisiteHint(second,[first,second])!, /等待/)
  assert.match(prerequisiteHint(second,[{...first,state:'dismissed'},second])!, /停止/)
  assert.equal(prerequisiteHint(first,[first,second]), null)
})

test('work leftover copy stays on workCopy', () => {
  assert.equal(workCopy.planHint, '按下方顺序编号。发送“确认执行计划”可按依赖派发同项目的全部步骤。')
  assert.equal(workCopy.draftHint, '可回复“确认派发”“修改草稿…”或“取消草稿”。')
  assert.notEqual(workCopy.handoffTitle, workCopy.handoffBody)
})
