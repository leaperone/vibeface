import assert from 'node:assert/strict'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { deviceCopy, recoveryCopy, securityCopy } from '@vibeface/client/identity/copy.ts'
import { recoveryTarget } from '@vibeface/client/identity/recovery-link.ts'
import { checkpoint, entry, governanceDevice, governanceScreen, liveNodesDevice, me, other, spare } from '../../lib/governance-test-harness.ts'

const root = fileURLToPath(new URL('../../../', import.meta.url))
class Field { value: string; files: unknown[]; constructor(value = '', files: unknown[] = []) { this.value = value; this.files = files } focus() {} }

function screen(file: string, device: Record<string, any>, pathname = '/', name?: string, props?: Record<string, unknown>) {
  return governanceScreen(root, `src/${file}`, device, {
    name, props,
    live: ['identity/recovery-controls', 'identity/security-settings', 'devices/device-members', 'devices/network-access'],
    globals: { window: { addEventListener() {}, removeEventListener() {} }, HTMLInputElement: Field, HTMLTextAreaElement: Field, document: { addEventListener() {}, removeEventListener() {}, activeElement: null, body: null, getElementById: () => null } },
    modules: {
      '@tanstack/react-router': { createFileRoute: () => (options: unknown) => options, useRouterState: () => pathname },
      '@vibeface/client/bots-context.tsx': { useBotsStore: () => ({}) },
      '@/components/arc/product-kit': { claimFocus() {}, useAction: () => ({ busy: null, error: null, run: (_: string, work: () => unknown) => work() }) },
      '@/lib/device-name': { defaultBrowserName: () => 'browser' },
      '@/lib/utils': { cn: () => '' },
      '@/lib/qr-code': { encodeQrCode: (link: string) => ({ kind: 'encoded', image: link }) },
      '@/lib/use-clipboard': { useClipboard: () => ({ state: { status: 'idle' } }) },
    },
  })
}

test('the devices page removes another device only after confirming', async () => {
  const { device, calls } = governanceDevice()
  const page = screen('routes/_app/devices.index.tsx', device)
  assert.ok(page.find('SettingsRow', '我的设备'))
  assert.equal(page.find('Button', deviceCopy.removeNamed('我的设备')), undefined)
  assert.equal(page.find('Button', deviceCopy.removeNamed('书房')), undefined)
  await page.press('Button', deviceCopy.removeNamed('旧手机'))
  assert.ok(page.page().includes(deviceCopy.removeNotice))
  await page.press('Button', '取消')
  assert.deepEqual(calls, [])
  for (const name of ['旧手机', '旧电脑']) {
    await page.press('Button', deviceCopy.removeNamed(name))
    assert.ok(page.find('SettingsRow', deviceCopy.removeAsk(name)))
    const confirm = page.all().find(item => item.type === 'Button' && item.props.variant === 'danger')
    assert.ok(confirm)
    confirm.props.onClick()
    await new Promise(setImmediate)
    page.render()
  }
  assert.deepEqual(calls, [['revoke', other], ['revoke', spare]])
  assert.deepEqual(page.toasts, [deviceCopy.removed('旧手机'), deviceCopy.removed('旧电脑')])
})

test('the devices page follows a node going offline without a manual refresh', async () => {
  const { device, settle, goOffline } = liveNodesDevice()
  const page = screen('routes/_app/devices.index.tsx', device)
  await settle()
  page.render()
  const badge = () => page.all().find(item => item.props.title === '书房电脑')?.props.action.props.children
  assert.equal(badge(), '在线')
  await goOffline()
  page.render()
  assert.equal(badge(), '离线')
})

test('the join approval switch says what a manager can do', () => {
  const { device } = governanceDevice()
  device.joins = [{ join_id: 'j', status: 'confirming', kind: 'client', name: '新手机', admin_id: me, code: '123456' }]
  const box = screen('routes/_app/devices.index.tsx', device).get('Checkbox', deviceCopy.manage)
  assert.equal(box.description, deviceCopy.manageHint)
})

test('a waiting recovery shows on every page and leads to settings', () => {
  const { device } = governanceDevice(true, true)
  for (const pathname of ['/', '/devices', '/settings/logs']) {
    const shell = screen('features/tickets/tickets-shell.tsx', device, pathname, 'TicketsShell')
    assert.ok(shell.all().some(item => item.type === 'Link' && item.props.to === '/settings' && shell.text(item).includes(recoveryCopy.pending)))
  }
  assert.ok(!screen('features/tickets/tickets-shell.tsx', device, '/settings', 'TicketsShell').page().includes(recoveryCopy.pending))
})

for (const [action, call] of [[recoveryCopy.stop, 'veto'], [recoveryCopy.confirm, 'approve']]) test(`settings can ${call} a waiting recovery after confirming`, async () => {
  const { device, calls } = governanceDevice(true, true)
  const page = screen('routes/_app/settings.tsx', device)
  await page.press('Button', action)
  assert.deepEqual(calls, [])
  await page.press('Button', action)
  assert.deepEqual(calls, [[call, checkpoint]])
})

test('a put-away recovery opens again from settings', async () => {
  const { device, calls } = governanceDevice(true, true)
  const page = screen('routes/_app/settings.tsx', device)
  await page.press('Button', recoveryCopy.itsMe)
  assert.equal(page.find('Button', recoveryCopy.stop), undefined)
  await page.press('SettingsRow', securityCopy.recovery)
  assert.equal(page.find('Button', recoveryCopy.itsMe), undefined)
  await page.press('Button', recoveryCopy.stop)
  await page.press('Button', recoveryCopy.stop)
  assert.deepEqual(calls, [['veto', checkpoint]])
})

test('settings and the reminder after a stop open the recovery password form', async () => {
  const { device, calls } = governanceDevice()
  const page = screen('routes/_app/settings.tsx', device)
  assert.equal(page.find('form'), undefined)
  await page.press('SettingsRow', securityCopy.password)
  assert.ok(page.find('form'))
  await page.press('Button', '取消')
  assert.equal(page.find('form'), undefined)
  device.rotateHint = true
  page.render()
  await page.press('Button', recoveryCopy.rotate)
  const file = new File(['fixture'], 'recovery.json')
  const fields: Record<string, Field> = { bundle: new Field('', [file]), old_password: new Field('old-passphrase'), password: new Field('new-passphrase-42'), confirm_password: new Field('new-passphrase-42') }
  page.get('form').onSubmit({ preventDefault() {}, currentTarget: { elements: { namedItem: (name: string) => fields[name] }, querySelectorAll: () => [] } })
  await new Promise(setImmediate)
  assert.equal(calls.length, 1)
  assert.equal(JSON.stringify(calls[0]), JSON.stringify(['replace', { file, oldPassword: 'old-passphrase', password: 'new-passphrase-42' }]))
})

test('a device without management sees none of these controls', () => {
  const { device } = governanceDevice(false, true)
  assert.equal(screen('routes/_app/devices.index.tsx', device).find('SettingsGroup'), undefined)
  assert.equal(screen('routes/_app/settings.tsx', device).find('SettingsGroup'), undefined)
})

test('settings show the QR code a phone scans to recover through this network', () => {
  const page = screen('routes/_app/settings.tsx', governanceDevice().device)
  assert.ok(page.find('SettingsDisclosure'))
  assert.deepEqual(recoveryTarget(page.get('img').src), { kind: 'gateway', address: 'https://node.example', device_id: entry })
  assert.ok(page.find('Button', '复制链接'))
})

test('a browser that knows no Node starts recovery from the file alone', async () => {
  const { device, calls } = governanceDevice()
  device.ready = null
  const page = screen('features/identity/recovery-controls.tsx', device, '/', 'RecoveryControls', { only: 'restore' })
  assert.ok(page.page().includes(recoveryCopy.autoTargetHint))
  const file = new File(['fixture'], 'recovery.json')
  const fields: Record<string, Field> = { bundle: new Field('', [file]), password: new Field('test-passphrase'), name: new Field('browser'), address: new Field(), device_id: new Field() }
  page.get('form').onSubmit({ preventDefault() {}, currentTarget: { elements: { namedItem: (name: string) => fields[name] }, querySelectorAll: () => [] } })
  await new Promise(setImmediate)
  assert.equal(JSON.stringify(calls), JSON.stringify([['begin', { file, password: 'test-passphrase', name: 'browser', entry: null }]]))
})

const recovery = 'features/identity/recovery-controls.tsx'

test('a file confirmed while the recovery waits is still confirmed when it takes effect', async () => {
  const { device } = governanceDevice()
  device.recovery = { status: 'waiting', effectiveAt: Date.now() + 3_600_000 }
  device.unsavedRecovery = { name: 'vibeface-recovery-ABCDEF12.json', code: 'ABCDEF12', attempted: true }
  screen(recovery, device, '/', 'RecoveryWaiting').get('Checkbox', recoveryCopy.keptApart).onCheckedChange(true)
  device.recovery = null; device.recovered = true
  const done = screen(recovery, device, '/', 'RecoveredStep')
  assert.equal(done.get('Checkbox', recoveryCopy.keptApart).checked, true)
  assert.equal(done.find('form'), undefined)
  await done.press('Button', '完成')
  assert.equal(device.recovered, false)
})

test('the step after a recovery lets the person through without a copy', async () => {
  const { device } = governanceDevice()
  device.recovered = true
  const page = screen(recovery, device, '/', 'RecoveredStep')
  assert.ok(page.page().includes(recoveryCopy.noCopy))
  assert.ok(page.find('form'))
  assert.equal(page.get('Button', '完成').disabled, true)
  assert.equal(page.get('Checkbox', recoveryCopy.keptApart).disabled, false)
  page.get('Checkbox', recoveryCopy.keptApart).onCheckedChange(true)
  page.render()
  await page.press('Button', '完成')
  assert.equal(device.recovered, false)
})

test('a finished password change clears its form even when the connection changed meanwhile', async () => {
  const { device } = governanceDevice()
  let generation = 1, finish = () => {}
  device.connectionGeneration = () => generation
  device.replaceRecoveryFile = () => new Promise<void>(resolve => { finish = () => { device.rotation = { ...device.rotation, done: true }; resolve() } })
  const page = screen(recovery, device, '/', 'RecoveryControls', { only: 'passphrase' })
  const fields: Record<string, Field> = { bundle: new Field('', [new File(['fixture'], 'recovery.json')]), old_password: new Field('old-passphrase'), password: new Field('new-passphrase-42'), confirm_password: new Field('new-passphrase-42') }
  page.get('form').onSubmit({ preventDefault() {}, currentTarget: { elements: { namedItem: (name: string) => fields[name] }, querySelectorAll: () => [fields.old_password, fields.password] } })
  generation++
  page.render()
  assert.equal(page.get('fieldset').disabled, true)
  finish()
  await new Promise(setImmediate)
  page.render()
  assert.equal(fields.old_password.value + fields.password.value, '')
  assert.ok(page.page().includes(recoveryCopy.replaced))
})

test('a failed password change still says why after the connection changed or the form remounted', async () => {
  const { device } = governanceDevice()
  let generation = 1
  device.connectionGeneration = () => generation
  device.replaceRecoveryFile = async () => { generation++; throw new Error(recoveryCopy.rotateNotSent) }
  const page = screen(recovery, device, '/', 'RecoveryControls', { only: 'passphrase' })
  const fields: Record<string, Field> = { bundle: new Field('', [new File(['fixture'], 'recovery.json')]), old_password: new Field('old-passphrase'), password: new Field('new-passphrase-42'), confirm_password: new Field('new-passphrase-42') }
  page.get('form').onSubmit({ preventDefault() {}, currentTarget: { elements: { namedItem: (name: string) => fields[name] }, querySelectorAll: () => [] } })
  await new Promise(setImmediate)
  page.render()
  assert.ok(page.get('InlineError').error.endsWith(recoveryCopy.rotateNotSent))
  device.rotation = { ...device.rotation, error: recoveryCopy.rotateConflict }
  assert.equal(screen(recovery, device, '/', 'RecoveryControls').get('InlineError').error, recoveryCopy.rotateConflict)
})

test('an unsettled password change offers only to go on with it', async () => {
  const { device, calls } = governanceDevice()
  device.rotation = { busy: false, pending: true, done: false, error: recoveryCopy.rotateUnknown }
  const page = screen(recovery, device, '/', 'RecoveryControls')
  assert.equal(page.get('InlineError').error, recoveryCopy.rotateUnknown)
  await page.press('Button', recoveryCopy.rotateResume)
  assert.deepEqual(calls, [['resume']])
  device.recovered = true
  const step = screen(recovery, device, '/', 'RecoveredStep')
  assert.equal(step.find('Checkbox', recoveryCopy.keptApart), undefined)
  assert.equal(step.find('form'), undefined)
  assert.ok(step.find('Button', recoveryCopy.rotateResume))
  device.recovered = false
  device.rotation = { busy: false, pending: false, done: true, error: '' }
  assert.ok(screen(recovery, device, '/', 'RecoveryControls').page().includes(recoveryCopy.replaced))
})
