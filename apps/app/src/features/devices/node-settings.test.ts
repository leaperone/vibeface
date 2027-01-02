import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { nodeSettingsCopy as copy } from '@vibeface/client/node-settings.ts'
import { screen, settingsNode } from '../../lib/screen-test-harness.ts'

const root = fileURLToPath(new URL('../../../', import.meta.url))
function open() {
  const node = settingsNode('node-1')
  let release = () => {}
  node.state.hold = new Promise(resolve => { release = resolve })
  const page = screen(root, 'src/routes/_app/devices.$deviceId.tsx', node.device, {
    modules: { '@tanstack/react-router': { createFileRoute: () => (route: object) => ({ ...route, useParams: () => ({ deviceId: 'node-1' }) }) } },
  })
  return { ...node, page, release: async () => { node.state.hold = null; release(); await page.settled() } }
}

test('node settings show the name, a loading state and readable controls', async () => {
  const { page, calls, release } = open()
  assert.equal(page.get('h1').children, '书房电脑')
  assert.ok(page.find('Skeleton', copy.loading))
  await release()
  assert.equal(page.find('Skeleton'), undefined)
  assert.equal(page.find('pre'), undefined)
  for (const shown of ['~/work', 'Codex', '未检查', '未安装', 'gpt-x']) assert.ok(page.page().includes(shown), shown)
  assert.ok(!page.page().includes('env_keys'))

  await page.act(() => page.get('Switch', '启用 Codex').onCheckedChange(true))
  assert.deepEqual(calls.at(-1), ['configure_provider', { provider: 'codex', target_node: 'node-1', execution: true }])
  assert.equal(page.get('Switch', '启用 Codex').checked, true)

  await page.act(() => page.get('Input', copy.rootInput).onChange({ target: { value: ' /data ' } }))
  await page.act(() => page.get('form').onSubmit({ preventDefault() {} }))
  assert.deepEqual(calls.at(-1), ['configure_node', { roots: ['/home/me/work', '/data'], target_node: 'node-1' }])
  assert.equal(page.get('Input', copy.rootInput).value, '')
  await page.press('Button', `${copy.remove} ~/work`)
  assert.deepEqual(calls.at(-1)?.[1].roots, ['/data'])

  await page.press('Button', copy.probe)
  assert.ok(page.page().includes('就绪') && page.page().includes(copy.probed))
})

test('a refused write says why and an unknown one is read back without resending', async () => {
  const { page, calls, state, release } = open()
  await release()
  state.fail = new Error('project root does not exist')
  await page.press('Button', '/srv')
  assert.match(page.page(), /添加操作没有完成文件夹不存在.*~\/work.*\/srv.*执行代理/, 'the outcome shows between the add button and the folders')

  calls.length = 0
  state.fail = Object.assign(new Error('remote configure_provider outcome unknown'), { code: 'outcome_unknown' })
  await page.act(() => page.get('Switch', '启用 Codex').onCheckedChange(true))
  assert.deepEqual(calls.map(([method]) => method), ['configure_provider', 'node_settings'])
  assert.match(page.page(), /检查可用性.*结果还没确认/)
  assert.match(page.page(), /文件夹不存在/, 'switching an agent keeps the folder outcome')
  await page.press('Button', '/srv')
  assert.match(page.page(), /添加已保存。~\/work.*检查可用性.*结果还没确认/)
  await page.act(() => page.get('Alert').onDismiss())
  assert.doesNotMatch(page.page(), /结果还没确认/)
  assert.match(page.page(), /已保存。/)
})
