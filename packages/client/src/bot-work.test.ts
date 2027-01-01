import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import { workCopy } from './bot-work.ts'

test('work leftover copy stays on workCopy', () => {
  assert.equal(workCopy.planHint, '按下方顺序编号。发送“确认执行计划”可按依赖派发同项目的全部步骤。')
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
  const banned = [workCopy.planHint, workCopy.draftHint, workCopy.syncFirst, workCopy.handoffTitle, workCopy.handoffBody]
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
