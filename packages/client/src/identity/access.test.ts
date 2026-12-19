import assert from 'node:assert/strict'
import test from 'node:test'
import { accessOf, returnPath } from './access.ts'
import { addDeviceCopy, deviceCopy, hoursUntil, joinCopy, nodeJoinCopy, recoveryCopy, waitingCopy, whenText } from './copy.ts'

const browser = { ready: false, phase: 'disconnected', joining: false, savedEntries: 0, invitation: false, offlineRetryMs: null }

test('a browser without a membership goes to the connect page', () => {
  for (const phase of ['disconnected', 'unpaired', 'removed', 'key_lost', 'blocked']) assert.deepEqual(accessOf({ ...browser, phase }), { kind: 'auth' }, phase)
  assert.deepEqual(accessOf({ ...browser, phase: 'connecting', savedEntries: 1, invitation: true }), { kind: 'auth' })
})

test('saved credentials that are still reconnecting or offline keep the page, never the connect page', () => {
  assert.deepEqual(accessOf({ ...browser, phase: 'reconnecting', savedEntries: 1 }), { kind: 'resuming', retryInSeconds: null })
  assert.deepEqual(accessOf({ ...browser, phase: 'reconnecting', savedEntries: 1, offlineRetryMs: 4200 }), { kind: 'resuming', retryInSeconds: 5 })
  assert.deepEqual(accessOf({ ...browser, phase: 'connecting', savedEntries: 1 }), { kind: 'loading' })
  assert.deepEqual(accessOf({ ...browser, phase: 'initializing' }), { kind: 'loading' })
  assert.deepEqual(accessOf({ ...browser, ready: true, phase: 'ready', savedEntries: 1 }), { kind: 'member' })
})

test('the connect page returns only to a page of this site', () => {
  assert.equal(returnPath('/b/bot?x=1'), '/b/bot?x=1')
  assert.equal(returnPath('/?conversation=c'), '/?conversation=c')
  for (const unsafe of [undefined, '', 'https://evil.example', '//evil.example', '/\\evil.example', '/connect?redirect=/inbox']) assert.equal(returnPath(unsafe), '/', String(unsafe))
})

test('a recovery wait reads in whole hours and as a day people say', () => {
  const now = new Date(2026, 9, 27, 22, 30).getTime()
  const hour = 3_600_000
  assert.equal(hoursUntil(now + 47.2 * hour, now), 48)
  assert.equal(hoursUntil(now + 60_000, now), 1)
  assert.equal(recoveryCopy.left(now + 2 * hour, now), '剩余 2 小时')
  assert.equal(recoveryCopy.left(now - 1, now), '马上生效')
  assert.equal(recoveryCopy.pickFile, '选一个恢复文件。')
  assert.equal(recoveryCopy.restoreTitle, '用恢复文件找回')
  assert.equal(joinCopy.elsewhere, '正在另一台管理设备上处理')
  assert.equal(joinCopy.showCodeAction, '显示安全码')
  assert.notEqual(joinCopy.showCodeAction, joinCopy.showCode)
  assert.equal(joinCopy.rejoinTitle, '需要重新加入')
  assert.equal(joinCopy.pasteInstead, '不扫了，粘贴链接')
  assert.notEqual(joinCopy.pasteInstead, joinCopy.paste)
  assert.equal(joinCopy.restart, '重新开始')
  assert.equal(addDeviceCopy.linkExpired, '链接已过期')
  assert.notEqual(addDeviceCopy.linkExpired, nodeJoinCopy.expired)
  assert.equal(addDeviceCopy.copyLink, '复制链接')
  assert.notEqual(addDeviceCopy.copyLink, addDeviceCopy.copyCommand)
  assert.equal(addDeviceCopy.generateLink, '生成链接')
  assert.notEqual(addDeviceCopy.generateLink, addDeviceCopy.regenerateLink)
  assert.notEqual(addDeviceCopy.generateLink, waitingCopy.createToken)
  assert.equal(waitingCopy.revokeNamed('办公'), '撤销 办公')
  assert.equal(waitingCopy.revokeNamed(''), '撤销 授权码')
  assert.notEqual(waitingCopy.revokeNamed(''), waitingCopy.unnamedToken)
  assert.equal(deviceCopy.originalDevice, '原来的设备')
  assert.equal(recoveryCopy.removeAfterEffective, '生效后移出')
  assert.notEqual(recoveryCopy.removeAfterEffective, recoveryCopy.autoEnter)
  assert.equal(whenText(new Date(2026, 9, 27, 23, 5).getTime(), now), '今天 23:05')
  assert.equal(whenText(new Date(2026, 9, 28, 9, 0).getTime(), now), '明天 09:00')
  assert.equal(whenText(new Date(2026, 9, 29, 22, 30).getTime(), now), '后天 22:30')
  assert.equal(whenText(new Date(2026, 9, 30, 8, 0).getTime(), now), '10月30日 08:00')
})
