import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { deviceCopy, recoveryCopy, securityCopy } from '@vibeface/client/identity/copy.ts'
import { recoveryLink } from '@vibeface/client/identity/recovery-link.ts'
import { checkpoint, entry, governanceDevice, governanceScreen, liveNodesDevice, me, other } from '../../../app/src/lib/governance-test-harness.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const file = { name: 'recovery.json', dispose: async () => {} }
const chosen = { canceled: false, assets: [{ uri: 'file:///r', name: file.name }] }
const named = { kind: 'gateway', address: 'https://named.example', device_id: entry } as const
const settle = () => new Promise(setImmediate)

function screen(path: string, device: Record<string, any>, name?: string, pick: () => Promise<unknown> = async () => chosen) {
  const asked: { title: string; message: string; buttons: { text: string; onPress?: () => void }[] }[] = []
  const went: unknown[] = []
  const page = governanceScreen(root, path, device, {
    name,
    live: ['recovery/recovery', 'recovery/security-settings', 'devices/device-members', 'lib/use-run', 'lib/use-selection-owner'],
    modules: {
      'react-native': { Alert: { alert: (title: string, message: string, buttons: { text: string }[]) => { asked.push({ title, message, buttons }) } } },
      'expo-router': { Stack: { Screen: 'Screen' }, useFocusEffect() {}, useRouter: () => ({ canDismiss: () => false, replace: (to: unknown) => went.push(to) }) },
      'expo-haptics': { notificationAsync: async () => {}, NotificationFeedbackType: {} },
      'expo-document-picker': { getDocumentAsync: pick },
      '@/platform': { self: '这台手机', defaultName: '手机' },
      '@/platform/files': { privateFiles: { run: (work: (active: () => boolean) => unknown) => work(() => true), retain: async () => ({ uri: 'file:///r' }), ownedFile: () => ({ ...file }), release() {}, releasePicker() {} } },
      'expo-clipboard': { getStringAsync: async () => recoveryLink(named) },
      '@/lib/layout': { useWide: () => false },
      '@/data/context': { useWorkspace: () => ({ connection: {} }) },
      '@/features/bots/phone-context': { usePhoneBots: () => null },
      '@vibeface/client/bots-context.tsx': { useBots: () => ({ state: { connected: true, bots: [], threads: {} }, store: {} }) },
    },
  })
  const answer = async (title: string, text: string) => {
    const last = asked.at(-1)
    assert.equal(last?.title, title)
    last?.buttons.find(button => button.text === text)?.onPress?.()
    await settle()
    page.render()
  }
  return { ...page, went, answer, asked }
}

test('the devices page removes another device only after confirming', async () => {
  const { device, calls } = governanceDevice()
  const page = screen('app/devices.tsx', device)
  assert.ok(page.find('SettingsRow', '我的设备'))
  assert.equal(page.find('Button', deviceCopy.removeNamed('我的设备')), undefined)
  assert.equal(page.find('Button', deviceCopy.removeNamed('书房')), undefined)
  assert.ok(page.find('Button', deviceCopy.removeNamed('旧电脑')))
  await page.press('Button', deviceCopy.removeNamed('旧手机'))
  await page.answer(deviceCopy.removeAsk('旧手机'), '取消')
  assert.deepEqual(calls, [])
  await page.press('Button', deviceCopy.removeNamed('旧手机'))
  await page.answer(deviceCopy.removeAsk('旧手机'), deviceCopy.remove)
  assert.deepEqual(calls, [['revoke', other]])
})

test('the devices page follows a node going offline without a manual refresh', async () => {
  const { device, settle: wait, goOffline } = liveNodesDevice()
  const page = screen('app/devices.tsx', device)
  await wait()
  page.render()
  assert.ok(page.find('Text', '在线'))
  await goOffline()
  page.render()
  assert.ok(page.find('Text', '离线'))
})

test('the join approval switch says what a manager can do', () => {
  const { device } = governanceDevice()
  device.joins = [{ join_id: 'j', status: 'confirming', kind: 'client', name: '新手机', admin_id: me, code: '123456' }]
  const page = screen('src/features/devices/join-requests.tsx', device, 'JoinRequests')
  assert.equal(page.get('Switch', deviceCopy.manage).accessibilityHint, deviceCopy.manageHint)
  assert.ok(page.page().includes(deviceCopy.manageHint))
})

test('home and devices lead a waiting recovery to settings', async () => {
  for (const path of ['app/index.tsx', 'app/devices.tsx']) {
    const page = screen(path, governanceDevice(true, true).device)
    const banner = page.all().find(item => item.type === 'Pressable' && page.text(item).includes(recoveryCopy.pending))
    assert.ok(banner, path)
    banner.props.onPress()
    assert.equal((page.went[0] as { pathname: string }).pathname, '/settings')
  }
})

for (const [action, title, call] of [[recoveryCopy.stop, recoveryCopy.stopAsk, 'veto'], [recoveryCopy.confirm, recoveryCopy.confirmAsk, 'approve']]) test(`settings can ${call} a waiting recovery after confirming`, async () => {
  const { device, calls } = governanceDevice(true, true)
  const page = screen('app/settings.tsx', device)
  await page.press('Button', action)
  assert.deepEqual(calls, [])
  await page.answer(title, action)
  assert.deepEqual(calls, [[call, checkpoint]])
})

test('a put-away recovery opens again from settings', async () => {
  const { device, calls } = governanceDevice(true, true)
  const page = screen('app/settings.tsx', device)
  await page.press('Button', recoveryCopy.itsMe)
  assert.equal(page.find('Button', recoveryCopy.stop), undefined)
  await page.press('SettingsRow', securityCopy.recovery)
  assert.equal(page.find('Button', recoveryCopy.itsMe), undefined)
  await page.press('Button', recoveryCopy.stop)
  await page.answer(recoveryCopy.stopAsk, recoveryCopy.stop)
  assert.deepEqual(calls, [['veto', checkpoint]])
})

test('settings and the reminder after a stop lead to the recovery password form', async () => {
  const { device, calls } = governanceDevice()
  device.rotateHint = true
  const settings = screen('app/settings.tsx', device)
  assert.equal(settings.get('SettingsRow', securityCopy.password).href, '/recovery')
  assert.equal(settings.get('Link', recoveryCopy.rotate).href, '/recovery')

  const form = screen('app/recovery.tsx', device)
  await form.press('Button', '选择恢复文件')
  form.get('Input', recoveryCopy.oldPassword).onChangeText('old-passphrase')
  form.get('Input', recoveryCopy.newPassword).onChangeText('new-passphrase-42')
  form.render()
  await form.press('Button', '换密码并保存新文件')
  assert.equal(JSON.stringify(calls), JSON.stringify([['replace', { file, oldPassword: 'old-passphrase', password: 'new-passphrase-42' }]]))
  device.unsavedRecovery = { name: 'vibeface-recovery-ABCDEF12.json', code: 'ABCDEF12', attempted: true }
  form.render()
  assert.ok(form.page().includes(recoveryCopy.saveNew))
  assert.ok(!form.page().includes(recoveryCopy.samePassword))
})

test('a device without management sees none of these controls', () => {
  const { device } = governanceDevice(false, true)
  assert.equal(screen('app/devices.tsx', device).find('SettingsGroup'), undefined)
  assert.equal(screen('app/settings.tsx', device).find('SettingsGroup'), undefined)
})

/** Opens the system picker and holds it open until `finish`. */
async function openPicker(path: string, device: Record<string, any>, name?: string) {
  let finish: (result: unknown) => void = () => {}, fail: (cause: Error) => void = () => {}
  const held = new Promise((resolve, reject) => { finish = resolve; fail = reject })
  const page = screen(path, device, name, () => held)
  await page.press('Button', '选择恢复文件')
  return { page, async finish(result: unknown = chosen) { finish(result); await settle(); page.render() }, async fail(cause: Error) { fail(cause); await settle(); page.render() } }
}
const forms = [['app/recovery.tsx', undefined], ['src/features/recovery/recovery.tsx', 'RecoveryRestore']] as const

for (const [path, name] of forms) test(`a recovery file chosen while the connection reconnects is kept in ${path}`, async () => {
  const { device } = governanceDevice()
  let generation = 1
  device.connectionGeneration = () => generation
  const { page, finish } = await openPicker(path, device, name)
  const ready = device.ready
  generation++; device.phase = 'reconnecting'; device.ready = null
  page.render()
  generation++; device.phase = 'ready'; device.ready = { ...ready, generation }
  page.render()
  generation++
  await finish()
  assert.deepEqual(page.asked, [])
  assert.ok(page.find('Button', file.name))
})

test('a recovery file that cannot be used says so', async () => {
  const { device } = governanceDevice()
  const moved = await openPicker('app/recovery.tsx', device)
  device.ready = { ...device.ready, principal: { ...device.ready.principal, network_id: '9'.repeat(64) } }
  moved.page.render()
  await moved.finish()
  assert.equal(moved.page.asked[0]?.title, '未能读取恢复文件')
  assert.match(moved.page.asked[0].message, /重新选择/)
  assert.ok(moved.page.find('Button', '选择恢复文件'))

  const empty = await openPicker('app/recovery.tsx', device)
  await empty.finish({ canceled: false, assets: null })
  assert.match(empty.page.asked[0]?.message ?? '', /重新选择/)

  const failed = await openPicker('app/recovery.tsx', device)
  device.review = { kind: 'recovery' }
  failed.page.render()
  await failed.fail(new Error('picker failed'))
  assert.equal(failed.page.asked[0]?.title, '未能读取恢复文件')

  device.review = null
  const cancelled = await openPicker('app/recovery.tsx', device)
  await cancelled.finish({ canceled: true, assets: null })
  assert.deepEqual(cancelled.page.asked, [])
})

test('a new phone starts recovery from the file alone, or through a Node it names', async () => {
  const { device, calls } = governanceDevice()
  device.ready = null
  const page = screen('src/features/recovery/recovery.tsx', device, 'RecoveryRestore')
  assert.ok(page.page().includes(recoveryCopy.autoTarget))
  const submit = async () => {
    await page.press('Button', '选择恢复文件')
    page.get('Input', '恢复密码').onChangeText('test-passphrase')
    page.render()
    await page.press('Button', '下一步')
  }
  await submit()
  await page.press('Button', recoveryCopy.pickTarget)
  await page.press('Button', '粘贴')
  assert.ok(page.page().includes(named.address))
  await submit()
  await page.press('Button', recoveryCopy.useAutoTarget)
  await submit()
  assert.equal(JSON.stringify(calls.map(([, input]) => (input as { entry: unknown }).entry)), JSON.stringify([null, named, null]))
})

const recovery = 'src/features/recovery/recovery.tsx'
const kept = { name: 'vibeface-recovery-ABCDEF12.json', code: 'ABCDEF12', attempted: true }

test('a file confirmed while the recovery waits is still confirmed when it takes effect', async () => {
  const { device } = governanceDevice()
  device.recovery = { status: 'waiting', effectiveAt: Date.now() + 3_600_000 }
  device.unsavedRecovery = kept
  const waiting = screen(recovery, device, 'RecoveryWaiting')
  assert.ok(waiting.page().includes(recoveryCopy.closeAppOk))
  assert.ok(!waiting.page().includes('网址'))
  waiting.get('Switch', recoveryCopy.keptApart).onValueChange(true)
  device.recovery = null; device.recovered = true
  const done = screen(recovery, device, 'RecoveredStep')
  assert.equal(done.get('Switch', recoveryCopy.keptApart).value, true)
  assert.equal(done.find('Button', '选择恢复文件'), undefined)
  await done.press('Button', '完成')
  assert.equal(device.recovered, false)
})

test('the step after a recovery lets the person through without a copy, and asks for one it holds', async () => {
  const { device } = governanceDevice()
  device.recovered = true
  const stuck = screen(recovery, device, 'RecoveredStep')
  assert.ok(stuck.page().includes(recoveryCopy.noCopy))
  assert.ok(stuck.find('Button', '选择恢复文件'))
  assert.equal(stuck.get('Button', '完成').disabled, true)
  assert.equal(stuck.get('Switch', recoveryCopy.keptApart).disabled, false)
  stuck.get('Switch', recoveryCopy.keptApart).onValueChange(true)
  stuck.render()
  await stuck.press('Button', '完成')
  assert.equal(device.recovered, false)

  device.recovered = true; device.unsavedRecovery = { ...kept, attempted: false }
  const held = screen(recovery, device, 'RecoveredStep')
  assert.equal(held.get('Switch', recoveryCopy.keptApart).disabled, true)
  assert.equal(held.get('Button', '完成').disabled, true)
})

test('a finished password change clears its form even when the connection changed meanwhile', async () => {
  const { device } = governanceDevice()
  let generation = 1, finish = () => {}
  device.connectionGeneration = () => generation
  device.replaceRecoveryFile = () => new Promise<void>(resolve => { finish = () => { device.rotation = { ...device.rotation, done: true }; resolve() } })
  const form = screen('app/recovery.tsx', device)
  await form.press('Button', '选择恢复文件')
  form.get('Input', recoveryCopy.oldPassword).onChangeText('old-passphrase')
  form.get('Input', recoveryCopy.newPassword).onChangeText('new-passphrase-42')
  form.render()
  await form.press('Button', '换密码并保存新文件')
  generation++
  form.render()
  assert.equal(form.get('Button', '处理中').disabled, true)
  finish()
  await settle(); form.render()
  assert.ok(form.find('Button', '选择恢复文件'))
  assert.equal(form.get('Input', recoveryCopy.oldPassword).value, '')
  assert.equal(form.get('Input', recoveryCopy.newPassword).value, '')
  assert.ok(form.page().includes(recoveryCopy.replaced))
})

const unsettled = { busy: false, pending: true, done: false, error: recoveryCopy.rotateUnknown }

test('a failed password change still says why after the connection changed', async () => {
  const { device } = governanceDevice()
  let generation = 1
  device.connectionGeneration = () => generation
  device.replaceRecoveryFile = async () => { generation++; throw new Error(recoveryCopy.rotateNotSent) }
  const form = screen('app/recovery.tsx', device)
  await form.press('Button', '选择恢复文件')
  form.get('Input', recoveryCopy.oldPassword).onChangeText('old-passphrase')
  form.get('Input', recoveryCopy.newPassword).onChangeText('new-passphrase-42')
  form.render()
  await form.press('Button', '换密码并保存新文件')
  assert.ok(form.get('ErrorText').error.endsWith(recoveryCopy.rotateNotSent))
  assert.equal(form.get('Input', recoveryCopy.oldPassword).value, 'old-passphrase')
})

test('an unsettled password change offers only to go on with it, and clears the form once settled', async () => {
  const { device, calls } = governanceDevice()
  device.replaceRecoveryFile = async () => { device.rotation = unsettled; throw new Error(recoveryCopy.rotateUnknown) }
  const form = screen('app/recovery.tsx', device)
  await form.press('Button', '选择恢复文件')
  form.get('Input', recoveryCopy.oldPassword).onChangeText('old-passphrase')
  form.get('Input', recoveryCopy.newPassword).onChangeText('new-passphrase-42')
  form.render()
  await form.press('Button', '换密码并保存新文件')
  assert.equal(form.get('ErrorText').error, recoveryCopy.rotateUnknown)
  assert.equal(form.find('Button', '换密码并保存新文件'), undefined)
  await form.press('Button', recoveryCopy.rotateResume)
  assert.deepEqual(calls, [['resume']])
  assert.equal(screen('app/settings.tsx', device).get('SettingsRow', securityCopy.password).description, recoveryCopy.rotatePending)
  device.recovered = true
  const step = screen(recovery, device, 'RecoveredStep')
  assert.equal(step.find('Switch', recoveryCopy.keptApart), undefined)
  assert.ok(step.find('Button', recoveryCopy.rotateResume))
  device.recovered = false
  device.rotation = { busy: false, pending: false, done: true, error: '' }
  form.render()
  assert.ok(form.page().includes(recoveryCopy.replaced))
  assert.ok(form.find('Button', '选择恢复文件'))
  assert.equal(form.get('Input', recoveryCopy.newPassword).value, '')
  assert.equal(form.get('ErrorText').error, '')
})

test('naming another Node takes away the error of the last try', async () => {
  const { device } = governanceDevice()
  device.ready = null
  device.beginRecovery = async () => { throw new Error(recoveryCopy.noNode) }
  const page = screen(recovery, device, 'RecoveryRestore')
  const shown = () => page.get('ErrorText').error
  const fail = async () => {
    page.get('Input', '恢复密码').onChangeText('test-passphrase')
    page.render()
    await page.press('Button', '下一步')
    assert.ok(shown().includes(recoveryCopy.noNode))
  }
  await page.press('Button', '选择恢复文件')
  await fail()
  await page.press('Button', recoveryCopy.pickTarget)
  assert.equal(shown(), '')
  await page.press('Button', '粘贴')
  await fail()
  await page.press('Button', recoveryCopy.useAutoTarget)
  assert.equal(shown(), '')
})
