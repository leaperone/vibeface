import assert from 'node:assert/strict'
import test from 'node:test'
import { changeAgent, changeTarget, executionTarget } from '@vibeface/client/execution-target.ts'
import { validateDispatchDraft } from '@vibeface/client/bots.ts'
import type { NodeInfo } from '@vibeface/client/nodes.ts'

const prev = { title: 'Build', prompt: 'Build', cwd: '/work/project', agent: 'codex', model: 'old-codex-model', target_node: 'mac' }
const win: NodeInfo = {
  device_id: 'win', name: 'Studio', online: true, local: false, revoked: false, head_hash: '', max_seq: 1,
  capabilities: { execution: ['codex', 'claude'], unavailable_agents: ['codex'], projects: ['C:\\work\\app'], available_models: { claude: ['small'] } },
}

test('changing computers replaces only unambiguous settings, and never carries over another provider model', () => {
  assert.deepEqual(executionTarget([{ ...win, capabilities: { execution: ['pi', 'cursor'] } }], 'win').agents, [])
  assert.deepEqual(changeTarget(prev, 'win', [win]), { ...prev, target_node: 'win', cwd: 'C:\\work\\app', agent: 'claude', model: '' })
  assert.equal(changeTarget(prev, 'mac', [win]), prev)
  assert.equal(changeAgent(prev, 'claude').model, '')
  assert.equal(changeAgent(prev, 'codex'), prev)
  assert.equal(changeTarget(prev, null, [win]).cwd, '')
  assert.equal(changeTarget(prev, 'win', [{ ...win, revoked: true }]).cwd, '')
  const multiple = { ...win, capabilities: { projects: ['C:\\work\\app', 'C:\\work\\api'] } }
  assert.equal(changeTarget(prev, 'win', [multiple]).cwd, '')
  assert.deepEqual(executionTarget([multiple], 'win').projects, multiple.capabilities.projects)
})

test('known unavailable models and agents block dispatch, unknown catalogs still reach target checks', () => {
  const draft = changeTarget(prev, 'win', [win])
  assert.equal(validateDispatchDraft(draft, [win]), null)
  assert.match(validateDispatchDraft({ ...draft, agent: 'codex' }, [win])!, /代理/)
  assert.match(validateDispatchDraft({ ...draft, model: prev.model }, [win])!, /模型/)
  assert.equal(validateDispatchDraft({ ...draft, model: 'small' }, [win]), null)
  assert.equal(validateDispatchDraft({ ...draft, model: 'custom' }, [{ ...win, capabilities: {} }]), null)
})
