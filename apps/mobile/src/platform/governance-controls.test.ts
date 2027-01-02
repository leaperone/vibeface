import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { deviceCopy, recoveryCopy, securityCopy } from '@vibeface/client/identity/copy.ts'
import { checkpoint, governanceDevice, governanceScreen, me, other } from '../../../app/src/lib/governance-test-harness.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const file = { name: 'recovery.json', dispose: async () => {} }
const settle = () => new Promise(setImmediate)

function screen(path: string, device: Record<string, any>, name?: string) {
  const asked: { title: string; buttons: { text: string; onPress?: () => void }[] }[] = []
  const went: unknown[] = []
  const page = governanceScreen(root, path, device, {
    name,
    live: ['recovery/recovery', 'recovery/security-settings', 'devices/device-members', 'lib/use-run', 'lib/use-selection-owner'],
    modules: {
      'react-native': { Alert: { alert: (title: string, _: string, buttons: { text: string }[]) => { asked.push({ title, buttons }) } } },
      'expo-router': { Stack: { Screen: 'Screen' }, useFocusEffect() {}, useRouter: () => ({ canDismiss: () => false, replace: (to: unknown) => went.push(to) }) },
      'expo-haptics': { notificationAsync: async () => {}, NotificationFeedbackType: {} },
      'expo-document-picker': { getDocumentAsync: async () => ({ canceled: false, assets: [{ uri: 'file:///r', name: file.name }] }) },
      '@/platform': { self: '这台手机', defaultName: '手机' },
      '@/platform/files': { privateFiles: { run: (work: (active: () => boolean) => unknown) => work(() => true), retain: async () => ({ uri: 'file:///r' }), ownedFile: () => file, release() {}, releasePicker() {} } },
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
  return { ...page, went, answer }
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
