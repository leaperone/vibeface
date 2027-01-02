export const ADVANCED_BOT_FIELDS = new Set(['project', 'memory', 'agent', 'model', 'target_node', 'cwd'])

export function shouldAutoExpandAdvanced(input: {
  pendingRequest: boolean
  remoteDiffFields: readonly string[]
  hasAdvancedBlocker: boolean
}): boolean {
  if (input.pendingRequest || input.hasAdvancedBlocker) return true
  return input.remoteDiffFields.some((field) => ADVANCED_BOT_FIELDS.has(field))
}

export function botSettingsExitAction(input: {
  busy: boolean
  reconciling: boolean
  dirty: boolean
  uncertain: boolean
}): 'blocked' | 'confirm' | 'close' {
  if (input.busy || input.reconciling) return 'blocked'
  if (input.dirty || input.uncertain) return 'confirm'
  return 'close'
}

export function ticketDraftAvailability(input: {
  connected: boolean
  unsaved: boolean
  busy: boolean
  sending: boolean
  reconciling: boolean
  uncertain: boolean
  pendingPhoneSync: boolean
}): { available: boolean; reason: string } {
  if (input.unsaved) return { available: false, reason: '请先保存本机回复' }
  if (input.busy || input.sending || input.reconciling) return { available: false, reason: '等待当前发送完成' }
  if (input.uncertain) return { available: false, reason: '请先确认上次发送状态' }
  if (!input.connected) return { available: false, reason: '节点离线，连上节点后可用' }
  if (input.pendingPhoneSync) return { available: false, reason: '等待手机对话同步到节点后可用' }
  return { available: true, reason: '由节点生成任务草稿，确认后才会派发' }
}

export function replyModeStatusText(input: {
  mode: 'auto' | 'node' | 'phone'
  usingPhone?: boolean
  connected: boolean
  locked: boolean
  unsaved: boolean
  busy: boolean
  sending: boolean
  reconciling: boolean
  uncertain: boolean
  ticketMode: boolean
  pendingPhoneSync: boolean
}): string {
  if (input.locked) {
    if (input.unsaved) return '请先保存本机回复后再切换'
    if (input.busy || input.sending || input.reconciling) return '当前发送完成后可切换'
    if (input.uncertain) return '请先确认发送状态后再切换'
    if (input.ticketMode) return '退出工单草稿后可切换'
    return '当前操作完成后可切换'
  }
  if (input.mode === 'auto') {
    if (!input.connected) return '节点离线，已自动切到手机 API'
    if (input.pendingPhoneSync) return '节点已重连，待同步完成后切回节点'
    if (input.usingPhone) return '本轮由手机回复，之后优先使用可用节点'
    return '节点无法回复时，自动切到手机 API'
  }
  if (input.mode === 'phone') {
    return '仅用手机 API 聊天，工单仍由节点执行'
  }
  if (input.pendingPhoneSync) return '有待同步的手机对话，同步前暂不可发往节点'
  if (!input.connected) return '节点离线，可切到手机 API 继续聊'
  return '仅由节点回复，工单需单独确认'
}

// Only invalid fields ask the user to complete the draft; waiting on an earlier step does not.
export function draftEditLabel(editing: boolean, draftProblem: string | null): string {
  return editing ? '收起编辑' : draftProblem ? '补全工单' : '编辑工单'
}
