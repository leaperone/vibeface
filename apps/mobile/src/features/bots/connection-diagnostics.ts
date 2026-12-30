import type { PhoneHistory } from '@vibeface/client/bot-history.ts'
import type { Link } from '@vibeface/client/lib/link.ts'
import type { Connection } from '@/data/types'

const paths = { lan: '局域网直连', direct: '外网直连', relay: '其他设备转发' }

// Only these facts can appear in a draft. Never copy raw logs, addresses or device identifiers.
export function diagnosticSummary(input: {
  connection: Pick<Connection, 'path' | 'retryAt'>
  link: Link
  queued: number | null
  network: 'Wi-Fi' | '蜂窝网络' | '无网络' | '其他网络' | '未知'
  now?: number
}) {
  const { connection, link, queued, network } = input
  const lines = [`手机网络为${network}。`]
  if (connection.path) lines.push(`上次通过${paths[connection.path]}连接。`)
  if (link.kind === 'connecting' || link.kind === 'offline') {
    if (link.attempt) lines.push(`已尝试连接 ${link.attempt} 次。`)
    if (link.kind === 'connecting') lines.push('正在连接节点。')
  }
  if (queued) lines.push(`当前排在第 ${queued} 位。`)
  const delay = connection.retryAt && Math.ceil((connection.retryAt - (input.now ?? Date.now())) / 1000)
  if (delay && delay > 0) lines.push(`约 ${delay} 秒后自动重试。`)
  return lines.join('')
}

type Diagnosis =
  | { kind: 'draft'; botId: string }
  | { kind: 'advice'; botId?: string; advice: string }

export function prepareConnectionDiagnosis(history: PhoneHistory | undefined, summary: string, preferred?: string): Diagnosis {
  const hint = '确认电脑已开机并运行 Vibeface 节点。同一 Wi-Fi 下请检查局域网权限，使用蜂窝网络时请确认电脑可以从外网访问。'
  const advice = (reason: string, botId?: string): Diagnosis => ({
    kind: 'advice', botId, advice: [summary, reason, hint].join('\n\n'),
  })
  if (!history?.bots.length) return advice('手机尚未保存 Bot。')
  const ordered = [...history.bots].sort((a, b) => history.lastActivity(b.bot_id) - history.lastActivity(a.bot_id))
  const bot = ordered.find(b => b.bot_id === preferred) ?? ordered.find(b => history.modelFor(b.bot_id)) ?? ordered[0]
  const id = bot.bot_id
  const view = history.view(id)
  if (!view.model) return advice('在对话顶部点 Bot 名称，选择手机 API 即可继续聊天。', id)
  if (view.draft || view.busy || view.unsaved || view.error) return advice('当前对话有待处理内容，已保留原状。', id)
  const draft = `手机连不上我的节点。${summary}请帮我逐步排查，告诉我先检查什么，如何确认连接恢复。`
  history.draft(id, draft, { kind: 'phone', ...view.model })
  return history.view(id).draft === draft ? { kind: 'draft', botId: id } : advice('无法保存排查草稿。', id)
}
