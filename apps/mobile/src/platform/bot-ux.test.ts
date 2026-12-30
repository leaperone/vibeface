import assert from 'node:assert/strict'
import test from 'node:test'
import {
  botSettingsExitAction,
  replyModeStatusText,
  shouldAutoExpandAdvanced,
  ticketDraftAvailability,
} from '../features/bots/bot-settings-state.ts'

test('bot settings exit guard blocks while busy, confirms when dirty or uncertain, and closes when clean', () => {
  assert.equal(botSettingsExitAction({ busy: true, reconciling: false, dirty: true, uncertain: false }), 'blocked')
  assert.equal(botSettingsExitAction({ busy: false, reconciling: true, dirty: false, uncertain: true }), 'blocked')
  assert.equal(botSettingsExitAction({ busy: false, reconciling: false, dirty: true, uncertain: false }), 'confirm')
  assert.equal(botSettingsExitAction({ busy: false, reconciling: false, dirty: false, uncertain: true }), 'confirm')
  assert.equal(botSettingsExitAction({ busy: false, reconciling: false, dirty: false, uncertain: false }), 'close')
})

test('advanced bot settings stay folded by default and auto-expand on pending request, advanced blocker, or advanced remote diff', () => {
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: false, remoteDiffFields: [], hasAdvancedBlocker: false }), false)
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: false, remoteDiffFields: ['name', 'instructions'], hasAdvancedBlocker: false }), false)
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: true, remoteDiffFields: [], hasAdvancedBlocker: false }), true)
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: false, remoteDiffFields: [], hasAdvancedBlocker: true }), true)
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: false, remoteDiffFields: ['cwd'], hasAdvancedBlocker: false }), true)
  assert.equal(shouldAutoExpandAdvanced({ pendingRequest: false, remoteDiffFields: ['model'], hasAdvancedBlocker: false }), true)
})

test('ticket draft action reports clear availability and disabled reasons', () => {
  const base = {
    connected: true,
    unsaved: false,
    busy: false,
    sending: false,
    reconciling: false,
    uncertain: false,
    pendingPhoneSync: false,
  }
  assert.equal(ticketDraftAvailability(base).available, true)
  assert.match(ticketDraftAvailability(base).reason, /确认后才会派发/)

  const offline = ticketDraftAvailability({ ...base, connected: false })
  assert.equal(offline.available, false)
  assert.match(offline.reason, /离线/)

  const pendingSync = ticketDraftAvailability({ ...base, pendingPhoneSync: true })
  assert.equal(pendingSync.available, false)
  assert.match(pendingSync.reason, /同步/)

  const uncertain = ticketDraftAvailability({ ...base, uncertain: true })
  assert.equal(uncertain.available, false)
  assert.match(uncertain.reason, /确认/)

  const unsaved = ticketDraftAvailability({ ...base, unsaved: true })
  assert.equal(unsaved.available, false)
  assert.match(unsaved.reason, /保存/)
})

test('reply mode status text stays concise and reflects mode, connectivity, lock, and pending sync', () => {
  const base = {
    mode: 'auto' as const,
    connected: true,
    locked: false,
    unsaved: false,
    busy: false,
    sending: false,
    reconciling: false,
    uncertain: false,
    ticketMode: false,
    pendingPhoneSync: false,
  }
  assert.match(replyModeStatusText(base), /自动切到手机 API/)
  assert.match(replyModeStatusText({ ...base, connected: false }), /已自动切到手机 API/)
  assert.match(replyModeStatusText({ ...base, pendingPhoneSync: true }), /待同步完成后切回节点/)
  assert.match(replyModeStatusText({ ...base, mode: 'phone' }), /仅用手机 API/)
  assert.match(replyModeStatusText({ ...base, mode: 'node' }), /仅由节点回复/)
  assert.match(replyModeStatusText({ ...base, mode: 'node', pendingPhoneSync: true }), /暂不可发往节点/)
  assert.match(replyModeStatusText({ ...base, locked: true, ticketMode: true }), /退出工单草稿/)
})
