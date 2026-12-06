import assert from 'node:assert/strict'
import test from 'node:test'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  appServerLinkLabels,
  endpointProtocolLabels,
  managerAfterModelPick,
  parseEndpointModelLines,
  type ManagerSettings,
  type ModelChoice,
} from './node.ts'

const manager = (overrides: Partial<ManagerSettings> = {}): ManagerSettings => ({
  provider: 'codex',
  workspace: '/tmp',
  model: 'a',
  reasoning_effort: 'high',
  backup: { automatic: false, candidates: [] },
  ...overrides,
})

const models: ModelChoice[] = [
  { id: 'a', name: 'A', default: true, effort: { state: 'selectable', options: ['low', 'high'], default: 'high' } },
  { id: 'b', name: 'B', default: false, effort: { state: 'provider_controlled' } },
]

test('parseEndpointModelLines splits commas and drops blanks', () => {
  assert.deepEqual(parseEndpointModelLines('a, b，c\n a \n'), ['a', 'b', 'c'])
  assert.deepEqual(parseEndpointModelLines('  \n,'), [])
})

test('managerAfterModelPick drops effort only when the next model is provider-controlled', () => {
  const current = manager()
  assert.equal(managerAfterModelPick(current, models, 'a'), null)
  assert.deepEqual(managerAfterModelPick(current, models, 'b'), { ...current, model: 'b', reasoning_effort: null })
  assert.deepEqual(managerAfterModelPick(current, models, 'c'), { ...current, model: 'c', reasoning_effort: 'high' })
  const cursor = manager({ provider: 'cursor', model: 'x' })
  assert.equal(managerAfterModelPick(cursor, models, ''), null)
  assert.deepEqual(managerAfterModelPick(cursor, models, 'b'), { ...cursor, model: 'b', reasoning_effort: null })
})

test('web and mobile AI settings import the shared labels instead of keeping copies', () => {
  const root = fileURLToPath(new URL('../../../../', import.meta.url))
  const files = [
    'apps/app/src/features/devices/ai-settings.tsx',
    'apps/mobile/app/ai.tsx',
  ]
  const canonical = [
    { rule: 'endpoint protocol labels come from endpointProtocolLabels', pattern: /openai_compatible:\s*['"]OpenAI 兼容['"]|label:\s*['"]OpenAI 兼容['"]/ },
    { rule: 'App Server link labels come from appServerLinkLabels', pattern: /CircleCheck,\s*['"]已连接['"]/ },
    { rule: 'model picks go through managerAfterModelPick', pattern: /nextChoice\?\.effort\.state === ['"]provider_controlled['"] \? null : manager\.reasoning_effort/ },
    { rule: 'OpenCode model lists go through parseEndpointModelLines', pattern: /modelText\.split\(\/\[,，\\n\]\/\)/ },
  ]
  const offenders = files.flatMap((path) => {
    const source = readFileSync(join(root, path), 'utf8')
    return canonical.filter(({ pattern }) => pattern.test(source)).map(({ rule }) => `${path}: ${rule}`)
  })
  assert.deepEqual(offenders, [], 'AI settings import the shared node helpers instead of keeping copies')
  assert.equal(endpointProtocolLabels.openai_compatible, 'OpenAI 兼容')
  assert.equal(appServerLinkLabels.connected, '已连接')
})
