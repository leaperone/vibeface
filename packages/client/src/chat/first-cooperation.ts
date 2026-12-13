import { useEffect, useRef, useState } from 'react'
import type { KeyValue } from '../lib/platform.ts'
import { networkKey, storageOf } from '../workspace/storage.ts'

export const cooperationExamples = [
  { label: '需要选择时再问我', text: '能继续的先做，需要我选择、补充信息或确认结果时告诉我。' },
  { label: '先给结论和下一步', text: '先给结论，再说下一步，需要时附上出处。' },
] as const

/** First-chat welcome copy, the same on web and mobile. Agreement + optional stay separate so each shell can compose them. */
export const firstCooperationCopy = {
  created: 'Bot 已创建',
  agentReady: '执行设备已就绪',
  agentPending: '执行设备待就绪',
  awaitingFirstReply: '首条回复尚未收到',
  firstAsk: '先帮我做一件事',
  agreement: '合作约定',
  optional: '可选',
  draftHint: '选择只填入可编辑草稿，由你发送；不会启动任务或增加权限。',
  skip: '跳过，直接聊天',
} as const

export function createdWelcomeLine(agentReady: boolean): string {
  return `${firstCooperationCopy.created} · ${agentReady ? firstCooperationCopy.agentReady : firstCooperationCopy.agentPending} · ${firstCooperationCopy.awaitingFirstReply}`
}

/** Remember only that this device has shown the optional guide, never a permission or a sent message. */
export function useFirstCooperation(storage: KeyValue, scope: { networkId: string; deviceId: string; botId: string }, visible: boolean) {
  const key = networkKey('first-cooperation.' + scope.deviceId + '.' + scope.botId, scope.networkId)
  const [visit, setVisit] = useState<{ key: string; show: boolean } | null>(null)
  const displayed = useRef<{ key: string; show: boolean } | null>(null)
  useEffect(() => {
    if (!visible || !scope.networkId || !scope.deviceId || !scope.botId) { displayed.current = null; setVisit(null); return }
    const local = storageOf(storage), show = displayed.current?.key === key ? displayed.current.show : local.readStorage(key, false) !== true
    displayed.current = { key, show }; setVisit({ key, show })
    if (show) local.writeStorage(key, true)
  }, [key, visible, storage])
  return {
    show: visible && visit?.key === key && visit.show,
    dismiss: () => { displayed.current = { key, show: false }; setVisit({ key, show: false }) },
  }
}
