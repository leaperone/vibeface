import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import { draftEdited, planCommand, planStepPrefix, resolveWork, workCopy } from './bot-work.ts'
import type { BotProposal, BotThread } from './bots.ts'

test('work leftover copy stays on workCopy', () => {
  assert.equal(workCopy.planHint, '按依赖顺序派发。同项目的全部步骤可以一起确认，也可以发送“确认执行计划”。')
  assert.equal(workCopy.draftHint, '可回复“确认派发”“修改草稿…”或“取消草稿”。')
  assert.equal(workCopy.syncFirst, '请先将手机对话同步到节点。')
  assert.notEqual(workCopy.handoffTitle, workCopy.handoffBody)
})

test('web and mobile do not rewrite leftover work command copy', () => {
  const files = [
    '../../../apps/app/src/features/bots/bots-home.tsx',
    '../../../apps/app/src/features/bots/proposal-card.tsx',
    '../../../apps/mobile/app/bot/[botId].tsx',
    '../../../apps/mobile/src/features/bots/proposal-card.tsx',
  ]
  const banned = Object.values(workCopy)
  for (const relative of files) {
    const source = readFileSync(new URL(relative, import.meta.url), 'utf8')
    for (const text of banned) {
      assert.equal(
        source.includes(`'${text}'`) || source.includes(`"${text}"`) || source.includes(`\`${text}\``),
        false,
        `${relative} still hardcodes ${text}`,
      )
    }
  }
})

test('web reuses leftover work and execution helpers instead of local copies', () => {
  const home = readFileSync(new URL('../../../apps/app/src/features/bots/bots-home.tsx', import.meta.url), 'utf8')
  assert.match(home, /from '@vibeface\/client\/bot-work\.ts'/)
  assert.match(home, /\bresolveWork\b/)
  assert.match(home, /\bprerequisiteHint\b/)
  assert.match(home, /\bworkCopy\b/)
  const proposal = readFileSync(new URL('../../../apps/app/src/features/bots/proposal-card.tsx', import.meta.url), 'utf8')
  assert.match(proposal, /from '@vibeface\/client\/execution-target\.ts'/)
  assert.match(proposal, /\bchangeTarget\b/)
  assert.match(proposal, /\bchangeAgent\b/)
  const files = [
    '../../../apps/app/src/features/bots/bot-form.tsx',
    '../../../apps/app/src/routes/_app/tickets.index.tsx',
    '../../../apps/app/src/routes/_app/tickets.$ticketId.tsx',
  ]
  for (const relative of files) {
    const source = readFileSync(new URL(relative, import.meta.url), 'utf8')
    assert.match(source, /from '@vibeface\/client\/execution-target\.ts'/, `${relative} missing execution-target import`)
    assert.match(source, /\bchangeTarget\b/, `${relative} missing changeTarget`)
    assert.match(source, /\bchangeAgent\b/, `${relative} missing changeAgent`)
  }
})

const read = (relative: string) => readFileSync(new URL(`../../../${relative}`, import.meta.url), 'utf8')
const first: BotProposal = { proposal_id: 'p1', state: 'pending', draft: { title: 'Build', prompt: 'compile', cwd: '/test', agent: 'codex' } }
const second: BotProposal = { proposal_id: 'p2', state: 'pending', draft: { ...first.draft, depends_on: [1] } }
function thread(...groups: BotProposal[][]): BotThread {
  return {
    bot: { bot_id: 'bot', name: 'A', call_ref: 'c', revision: 'v1', revision_order: '1', updated_at_ms: 1, project: '', instructions: '', memory: '', agent: 'codex', cwd: '/test' },
    messages: groups.map((proposals, i) => ({ role: 'assistant', content: '', proposals, message_id: `m${i}`, created_at_ms: i })),
  }
}

test('plan cards are numbered and single drafts are not', () => {
  assert.equal(planStepPrefix(0, 1), '')
  assert.equal(planStepPrefix(1, 3), '第 2 步 / 共 3 步 · ')
})

test('the plan button reuses the typed run_plan command for the only pending group', () => {
  const group = [first, second]
  const command = planCommand(thread(group), group)
  assert.equal(command, '确认执行计划')
  assert.deepEqual(resolveWork(command, thread(group)), { action: { kind: 'run_plan', proposal_id: 'p1', revision: 'v1' } })
  assert.ok('problem' in resolveWork(command, thread(group), id => id === 'p2')!)

  const started: BotProposal[] = [{ ...first, state: 'dispatching' }, second]
  const resume = planCommand(thread(started), started)
  assert.equal(resume, '继续执行计划')
  assert.deepEqual(resolveWork(resume, thread(started)), { action: { kind: 'run_plan', proposal_id: 'p2', revision: 'v1' } })

  const done = group.map(card => ({ ...card, state: 'dismissed' as const }))
  assert.equal(planCommand(thread(done), done), null)
  assert.equal(planCommand(thread([first]), [first]), null)
  assert.equal(planCommand(thread(group, [{ ...first, proposal_id: 'p3' }]), group), null)
  assert.equal(planCommand(null, group), null)
})

test('the plan button is hidden once a prerequisite did not succeed', () => {
  const ticket = { ticket_id: 't', call_ref: 'c', title: 'Build', target_node: 'n', dispatcher: 'n', agent: 'codex', cwd: '/test', created_at_ms: 1, updated_at_ms: 2 }
  const after = (step: Partial<BotProposal>) => {
    const group = [{ ...first, ...step }, second]
    return planCommand(thread(group), group)
  }
  assert.equal(after({ state: 'linked', ticket: { ...ticket, state: 'open' } }), '继续执行计划')
  assert.equal(after({ state: 'linked', ticket: { ...ticket, state: 'finished', outcome: 'completed' } }), '继续执行计划')
  assert.equal(after({ state: 'linked', ticket: { ...ticket, state: 'finished', outcome: 'failed' } }), null)
  assert.equal(after({ state: 'linked', ticket: { ...ticket, state: 'cancelled' } }), null)
  assert.equal(after({ state: 'dismissed' }), null)
  // The typed command still reaches the Node, which explains why.
  const stopped: BotProposal[] = [{ ...first, state: 'dismissed' }, second]
  assert.ok('action' in resolveWork(workCopy.resumePlan, thread(stopped))!)
})

test('unsent card edits are detected so a plan never runs the stale draft', () => {
  assert.equal(draftEdited(first.draft, { ...first.draft, model: '', target_node: null }), false)
  assert.equal(draftEdited(first.draft, { ...first.draft, prompt: 'changed' }), true)
  assert.equal(draftEdited(first.draft, { ...first.draft, target_node: 'node-2' }), true)
})

test('web and mobile wire step numbers and the plan button', () => {
  for (const file of ['apps/app/src/features/bots/bots-home.tsx', 'apps/mobile/app/bot/[botId].tsx']) {
    const source = read(file)
    assert.match(source, /planCommand\(thread, message\.proposals\)/, file)
    assert.match(source, /stepPrefix=\{planStepPrefix\(/, file)
    assert.match(source, /resolveWork\(command, thread, proposalLocked\)/, file)
    assert.match(source, /store\.sendMessage\([^,]+, resolved\.action, command\)/, file)
  }
  for (const file of ['apps/app/src/features/bots/proposal-card.tsx', 'apps/mobile/src/features/bots/proposal-card.tsx']) {
    assert.equal(read(file).match(/\{stepPrefix\}/g)?.length, 6, file)
  }
})

test('ticket drafting copy says the model drafts', () => {
  assert.match(workCopy.ticketDraftHint, /模型/)
  const home = read('apps/app/src/features/bots/bots-home.tsx')
  assert.match(home, /workCopy\.ticketDraftHint/)
  assert.doesNotMatch(home, /不调(用)?模型/)
})
