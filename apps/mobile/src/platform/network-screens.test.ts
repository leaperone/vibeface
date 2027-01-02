import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { joinCopy, switchCopy } from '@vibeface/client/identity/copy.ts'
import { knownDeviceText } from '@vibeface/client/lib/errors.ts'
import { nodeSettingsCopy as copy } from '@vibeface/client/node-settings.ts'
import { screen, settingsNode } from '../../../app/src/lib/screen-test-harness.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const nodeId = 'a'.repeat(64)
const entry = { kind: 'gateway', address: 'https://gate.example', device_id: nodeId }
const link = 'vibeface://join/vibeface1ticket'

function open(file: string, device: Record<string, any>, modules: Record<string, Record<string, unknown>> = {}, extra: { name?: string; props?: Record<string, unknown> } = {}) {
  const asked: { title: string; buttons: { text: string; onPress?: () => void }[] }[] = []
  const went: unknown[] = []
  const keyboard = { dismissed: 0 }
  const router = { push: (to: unknown) => went.push(to), back() {} }
  const page = screen(root, file, device, {
    ...extra,
    live: ['lib/use-run', 'lib/join-link', 'lib/factory-reset', 'devices/join-requests', 'platform/remote-notifications'],
    modules: {
      'react-native': { Alert: { alert: (title: string, _: string, buttons: { text: string }[]) => { asked.push({ title, buttons }) } }, Appearance: { setColorScheme() {} }, Keyboard: { dismiss: () => { keyboard.dismissed++ } }, useWindowDimensions: () => ({ width: 400, height: 800 }) },
      'expo-router': { router, useRouter: () => router, usePathname: () => '/', useFocusEffect() {}, useLocalSearchParams: () => ({ deviceId: nodeId, link }) },
      'expo-linking': { useLinkingURL: () => null },
      'react-native-reanimated': { default: { View: 'View' }, useReducedMotion: () => true },
      uniwind: { Uniwind: { setTheme() {} }, useCSSVariable: () => ['#000', '#fff'] },
      '@/platform': { self: '这台手机', defaultName: '手机', mobilePlatform: { secure: { ticketDecode: () => JSON.stringify({ entry_id: nodeId }) } } },
      '@/components/kit': { toneText: {} },
      '@/lib/utils': { cn: (...values: unknown[]) => values.filter(Boolean).join(' ') },
      '@/features/bots/phone-context': { usePhoneBots: () => null },
      '@/data/context': { useWorkspace: () => ({ session: { phase: 'unjoined' }, members: [], actions: { join: device.join, cancelJoin() {} } }) },
      ...modules,
    },
  })
  return { ...page, asked, went, keyboard }
}

const member = (extra: Record<string, unknown> = {}) => ({
  ready: { principal: { can_manage: true, network_id: 'network', source: 'membership' }, entry, info: { name: '书房电脑' }, generation: 1, isCurrent: () => true },
  identity: { deviceId: 'phone' }, directory: { members: [] }, joins: [], connectionGeneration: () => 1, refreshDirectory: async () => {},
  ...extra,
})

test('disconnecting asks first', async () => {
  let left = 0
  const page = open('app/settings.tsx', member({ disconnect: () => { left++ } }))
  await page.press('Button', '断开当前网络')
  assert.equal(left, 0)
  assert.equal(page.asked[0].title, '断开当前网络？')
  page.asked[0].buttons.find(button => button.text === '断开')?.onPress?.()
  assert.equal(left, 1)
})

const away = (extra: Record<string, unknown> = {}) => ({
  phase: 'disconnected', ready: null, entries: [entry], error: '', connectionGeneration: () => 1,
  entryName: () => '书房电脑', linkTarget: (value: string) => value ? 'other' : null, checkInvite: async () => 'open',
  ...extra,
})

test('a disconnected phone can go back to its network from the join page', async () => {
  let resumed = 0
  const page = open('app/join.tsx', away({ resume: () => { resumed++ } }))
  assert.match(page.page(), /书房电脑/)
  await page.press('Button', '重新连接')
  assert.equal(resumed, 1)
  assert.equal(open('app/join.tsx', away({ entries: [] })).find('Button', '重新连接'), undefined)
})

test('a refused join on a disconnected phone shows the real reason beside 重新连接', async () => {
  const page = open('app/join.tsx', away({ join: async () => { throw new Error('device is already a member or was revoked') } }))
  await page.act(() => page.get('Textarea', '加入链接').onChangeText(link))
  await page.press('Button', joinCopy.join)
  assert.ok(page.page().includes(knownDeviceText))
  assert.ok(page.find('Button', '重新连接'))
})

test('switching networks while online erases without calling removed push methods', async () => {
  const calls: string[] = []
  const device = member({ linkTarget: () => 'other', factoryReset: async () => { calls.push('erase') } })
  Object.assign(device.ready, { rpc: async (method: string) => { calls.push(method); throw new Error('unsupported method') } })
  const page = open('app/switch-network.tsx', device, { 'expo-linking': { useLinkingURL: () => link } })
  await page.press('Button', switchCopy.confirm)
  assert.deepEqual(calls, ['erase'])
})

for (const file of ['app/settings.tsx', 'app/devices.tsx']) test(`${file} shows waiting join requests`, async () => {
  const started: string[] = []
  const device = member({ joins: [{ join_id: 'j1', invite_id: 'i1', status: 'pending', kind: 'client', name: '新手机' }], startApproval: async (id: string) => { started.push(id) } })
  Object.assign(device.ready, { rpc: async () => ({ nodes: [] }), subscribe: () => () => {} })
  const page = open(file, device)
  assert.match(page.page(), /新手机 想加入/)
  assert.deepEqual(started, [])
  await page.press('Button', joinCopy.showCodeAction)
  assert.deepEqual(started, ['j1'])
})

for (const session_path of [{ kind: 'gateway' }, { kind: 'quic', upstream_device_id: 'b'.repeat(64), return_path: { kind: 'direct' } }]) test(`查看连接路径 shows the hops in place (${session_path.kind})`, async () => {
  const device = member()
  Object.assign(device.ready, { rpc: async () => ({ nodes: [], session_path }) })
  const page = open('src/components/connection-pill.tsx', device, {}, { name: 'ConnectionMenu', props: { connection: { state: 'online', entry: '书房电脑', path: 'relay', retryAt: null } } })
  const trigger = page.get('Button')
  trigger.ref.current = { measureInWindow: (done: (...box: number[]) => void) => done(0, 0, 40, 40) }
  await page.act(() => trigger.onPress())
  await page.press('Button', '查看连接路径')
  assert.deepEqual(page.went, [])
  for (const shown of ['这台手机', '加密转发', '转发节点', 'https://gate.example', '直连']) assert.ok(page.page().includes(shown), shown)
})

test('node settings show the name, loading, per-agent switches and failures', async () => {
  const { device, calls, state } = settingsNode(nodeId)
  let release = () => {}
  state.hold = new Promise(resolve => { release = resolve })
  const page = open('app/device/[deviceId].tsx', device)
  assert.ok(page.page().includes('书房电脑') && page.page().includes(copy.loading))
  state.hold = null; release(); await page.settled()
  for (const shown of ['~/work', 'Codex', '未检查', '未安装']) assert.ok(page.page().includes(shown), shown)
  assert.ok(!page.page().includes('env_keys'))
  assert.equal(page.get('Input', copy.rootInput).placeholder, '~/projects')

  state.fail = new Error('management permission or local operator access required')
  await page.act(() => page.get('Switch', '启用 Codex').onValueChange(true))
  assert.match(page.page(), /检查可用性只有管理设备能做这个操作/)
  await page.act(() => page.get('Switch', '启用 Codex').onValueChange(true))
  assert.equal(page.get('Switch', '启用 Codex').value, true)
  assert.doesNotMatch(page.page(), /只有管理设备/)

  state.fail = new Error('project root does not exist')
  await page.act(() => page.get('Input', copy.rootInput).onChangeText('/missing'))
  await page.press('Button', copy.add)
  assert.equal(page.keyboard.dismissed, 1)
  assert.match(page.page(), /添加文件夹不存在.*~\/work.*\/srv.*执行代理.*已保存。/, 'the outcome shows between the add button and the folders')
  await page.act(() => page.get('Switch', '启用 Codex').onValueChange(false))
  assert.match(page.page(), /添加文件夹不存在/, 'switching an agent keeps the folder outcome')
  await page.press('Button', '/srv')
  assert.deepEqual(calls.at(-1), ['configure_node', { roots: ['/home/me/work', '/srv'], target_node: nodeId }])
  await page.press('Button', copy.probe)
  assert.ok(page.page().includes('就绪'))
})
