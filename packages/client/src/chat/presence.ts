import { providerNames } from '../lib/node.ts'
import type { LiveProgress } from '../lib/progress.ts'
import { elapsedLabel } from '../workspace/elapsed.ts'
import { queueHoldLabels } from '../workspace/labels.ts'
import { inJobGroup, type ManagerJob, type ProviderStage } from '../workspace/types.ts'
import type { PendingMessage } from './types.ts'

/**
 * What the bot is doing about the person's newest message, from the moment they send it until its reply is complete.
 * Every label states a recorded fact: the outbox's delivery, the job's queue hold or provider stage, or the running tool.
 */
export type ReplyPresence = {
  phase: 'sending' | 'delivered' | 'held' | 'starting' | 'thinking' | 'tool' | 'stalled' | 'stopping' | 'unreachable'
  label: string
  /** When the wait began, by this device's clock; the row counts from it. */
  since: number | null
  /** Progress is arriving or expected any moment, so the label may shimmer. */
  active: boolean
}

/** Silence this long from a running turn reads as waiting on the provider, not as thinking. */
export const STALLED_AFTER_MS = 60_000
/** The clock stays hidden for a wait shorter than this. */
export const ELAPSED_AFTER_MS = 5_000
/** A sent message already in the history counts as awaiting its job for this long. */
const DELIVERED_GRACE_MS = 15_000

const stageLabels: Partial<Record<ProviderStage, string>> = {
  validate: '正在检查设置', install: '正在检查程序', launch: '正在启动 AI 程序', authentication: '正在检查登录状态',
  model_list: '正在检查模型', session_start: '正在开始会话', turn_start: '正在提交消息', compact: '正在整理上下文',
}
const toolLabels: Record<string, string> = {
  command: '正在运行命令', 'file change': '正在修改文件', 'web search': '正在联网搜索', codex: '正在交给 Codex',
}

type PresenceInput = {
  /** Sends of this conversation the history does not hold yet. */
  pending: readonly Pick<PendingMessage, 'message_id' | 'created_at_ms' | 'delivery' | 'rejected'>[]
  /** The newest history message, when the person wrote it. */
  newestSent?: { message_id: string; created_at_ms: number } | null
  jobs: readonly Pick<ManagerJob, 'state' | 'hold_reason' | 'runtime' | 'message_id' | 'trigger'>[]
  progress: readonly LiveProgress[]
  /** When each known message was written, to start the clock at the message a job answers. */
  sentAt: (message_id: string) => number | undefined
  reachable: boolean
  now: number
}

export function replyPresence({ pending, newestSent, jobs, progress, sentAt, reachable, now }: PresenceInput): ReplyPresence | null {
  const unfinished = jobs.filter((job) => inJobGroup('unfinished', job.state))
  const job = unfinished.find((item) => inJobGroup('replying', item.state)) ?? unfinished[0]
  if (job) {
    const since = (job.message_id ? sentAt(job.message_id) : undefined) ?? job.runtime?.attempted_at_ms ?? null
    if (unfinished.some((item) => item.state === 'cancelling')) return { phase: 'stopping', label: '正在停止', since: null, active: false }
    if (!reachable) return { phase: 'unreachable', label: '暂时收不到进展', since, active: false }
    if (!inJobGroup('replying', job.state)) return { phase: 'held', label: job.hold_reason ? queueHoldLabels[job.hold_reason] : '排队中', since, active: false }
    const live = progress.find((item) => item.kind === 'manager' && item.trigger === job.trigger)
    if (live?.tool) return { phase: 'tool', label: toolLabels[live.tool] ?? '正在使用工具', since, active: true }
    const stage = job.runtime && !live ? stageLabels[job.runtime.stage] : undefined
    if (stage) return { phase: 'starting', label: stage, since, active: true }
    const heard = Math.max(live?.at ?? 0, job.runtime?.attempted_at_ms ?? 0)
    if (heard && now - heard >= STALLED_AFTER_MS) {
      return { phase: 'stalled', label: `还在等 ${job.runtime ? providerNames[job.runtime.provider] : 'AI'} 响应`, since, active: false }
    }
    return { phase: 'thinking', label: '思考中', since, active: true }
  }
  const sending = pending.filter((item) => !item.rejected && item.delivery !== 'unknown').at(-1)
  if (sending) {
    return sending.delivery === 'accepted'
      ? { phase: 'delivered', label: '已送达，等待开始', since: sending.created_at_ms, active: true }
      : { phase: 'sending', label: '正在发送', since: sending.created_at_ms, active: true }
  }
  // A job that already ended for it, replied or not, is the answer; nothing is still on its way.
  if (newestSent && now - newestSent.created_at_ms < DELIVERED_GRACE_MS && !jobs.some((item) => item.message_id === newestSent.message_id)) {
    return { phase: 'delivered', label: '已送达，等待开始', since: newestSent.created_at_ms, active: true }
  }
  return null
}

/** The clock beside a presence label, or null while the wait is still short. */
export function presenceElapsed(presence: Pick<ReplyPresence, 'since'>, now: number): string | null {
  return presence.since != null && now - presence.since >= ELAPSED_AFTER_MS ? elapsedLabel(now - presence.since) : null
}

/** How long a finished reply took, from the message it answers; null for a quick one or an unknown start. */
export function replyDuration(sentAtMs: number | undefined, repliedAtMs: number): string | null {
  return sentAtMs != null && repliedAtMs - sentAtMs >= ELAPSED_AFTER_MS ? elapsedLabel(repliedAtMs - sentAtMs) : null
}
