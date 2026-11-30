import type { Mood } from '../avatar/face.ts'
import { providerNames } from '../lib/node.ts'
import type { LiveProgress } from '../lib/progress.ts'
import { elapsedLabel } from '../workspace/elapsed.ts'
import { queueHoldLabels } from '../workspace/labels.ts'
import { inJobGroup, type ManagerJob, type ProviderStage, type QueueHoldReason } from '../workspace/types.ts'
import type { PendingMessage } from './types.ts'

/**
 * What the bot is doing about the person's newest message, from the moment they send it until its reply is complete.
 * Every label states a recorded fact: the outbox's delivery, the job's queue hold or provider stage, a running tool,
 * or what this device has and has not heard.
 */
export type ReplyPresence = {
  phase: 'sending' | 'delivered' | 'held' | 'starting' | 'thinking' | 'tool' | 'landing' | 'quiet' | 'stopping' | 'offline' | 'unreachable'
  label: string
  /** When the wait began, as the message records it; devices' clocks may differ, so the row never counts below zero. */
  since: number | null
  /** Progress is arriving or expected any moment, so the label may shimmer. */
  active: boolean
}

/** A running turn this device heard from, then not for this long, is quiet rather than thinking. */
const QUIET_AFTER_MS = 60_000
/** The clock stays hidden for a wait shorter than this. */
const ELAPSED_AFTER_MS = 5_000
/** A sent message already in the history counts as awaiting its job for this long. */
const DELIVERED_GRACE_MS = 15_000

/** The chat's own words for the holds a person meets there; the rest read as they do on the task pages. */
const holdLabels: Partial<Record<QueueHoldReason, string>> = {
  active_turn: '等上一条回复完成', steering_settlement: '等补充的话并入当前回复',
  backend_config_pending: '等当前回复完成后切换设置', earlier_input: '等前面的消息先发出',
}
/** Every step before the provider takes the turn; they pass too fast to name one by one. */
const starting: readonly ProviderStage[] = ['validate', 'install', 'launch', 'authentication', 'model_list', 'session_start', 'turn_start']
const toolLabels: Record<string, string> = {
  command: '正在运行命令', 'file change': '正在修改文件', 'web search': '正在联网搜索', codex: '正在交给 Codex',
}

type PresenceInput = {
  conversationId: string
  /** Sends of this conversation the history does not hold yet. */
  pending: readonly Pick<PendingMessage, 'message_id' | 'created_at_ms' | 'delivery' | 'rejected' | 'receipt'>[]
  /** The newest history message, when the person wrote it. */
  newestSent?: { message_id: string; created_at_ms: number } | null
  jobs: readonly Pick<ManagerJob, 'state' | 'hold_reason' | 'runtime' | 'message_id' | 'reply_message_id' | 'trigger'>[]
  progress: readonly LiveProgress[]
  /** When a message this device's history holds was written, to start the clock at the message a job answers. */
  sentAt: (message_id: string) => number | undefined
  /** `offline`: this device lost its connection. `unreachable`: the device running the bot cannot be reached. */
  connection: 'online' | 'offline' | 'unreachable'
  now: number
}

/** Still on its way: a refused or unconfirmed send is the inbox's to explain, not a wait. */
const awaitsDelivery = (item: Pick<PendingMessage, 'delivery' | 'rejected' | 'receipt'>) =>
  !item.rejected && item.delivery !== 'unknown' && item.receipt?.stage !== 'refused' && item.receipt?.stage !== 'unknown'

/** This device's connection as the presence row records it. */
export const replyConnection = (online: boolean, reachable: boolean | undefined): PresenceInput['connection'] =>
  !online ? 'offline' : reachable === false ? 'unreachable' : 'online'

/** Sends still on the way: awaiting delivery and not yet in this device's history. */
export function pendingOnTheWay<T extends Pick<PendingMessage, 'message_id' | 'delivery' | 'rejected' | 'receipt'>>(
  pending: readonly T[],
  messages: readonly { message_id: string }[],
): T[] {
  return pending.filter((item) => awaitsDelivery(item) && !messages.some((message) => message.message_id === item.message_id))
}

/** A new send's wait gets its own row while an older reply still streams; the rest sits under that reply. */
export function presenceOwnRow(presence: ReplyPresence | null, streaming: boolean): presence is ReplyPresence {
  return presence != null && (!streaming || presence.phase === 'sending' || presence.phase === 'delivered' || presence.phase === 'held')
}

export function replyPresence({ conversationId, pending, newestSent, jobs, progress, sentAt, connection, now }: PresenceInput): ReplyPresence | null {
  const landed = (id: string | undefined) => id !== undefined && sentAt(id) !== undefined
  const heardOf = (job: { trigger: string }) => progress.find((item) => item.kind === 'manager' && item.conversation_id === conversationId && item.trigger === job.trigger)
  // A job whose reply this device already shows is done here, whatever the scheduler snapshot still says.
  const unfinished = jobs.filter((job) => inJobGroup('unfinished', job.state) && !landed(job.reply_message_id))
  // The turn that holds the reply, not a message steered into it: the one heard from, else the one running.
  const turns = unfinished.filter((item) => inJobGroup('replying', item.state))
  const job = turns.find(heardOf) ?? turns.find((item) => item.state !== 'steering') ?? turns[0] ?? unfinished[0]
  if (job) {
    const since = (job.message_id ? sentAt(job.message_id) : undefined) ?? null
    if (unfinished.some((item) => item.state === 'cancelling')) return { phase: 'stopping', label: '正在停止', since: null, active: false }
    if (connection === 'offline') return { phase: 'offline', label: '本机已断线，重连后继续显示', since, active: false }
    if (connection === 'unreachable') return { phase: 'unreachable', label: 'Bot 所在设备暂时连不上', since, active: false }
    if (!inJobGroup('replying', job.state)) return { phase: 'held', label: job.hold_reason ? holdLabels[job.hold_reason] ?? queueHoldLabels[job.hold_reason] : '排队中', since, active: false }
    const live = heardOf(job)
    const tool = live?.tools.at(-1)
    if (tool) return { phase: 'tool', label: toolLabels[tool.name] ?? '正在使用工具', since, active: true }
    if (!live && job.runtime?.stage === 'compact') return { phase: 'starting', label: '正在整理上下文', since, active: true }
    if (!live && job.runtime && starting.includes(job.runtime.stage)) return { phase: 'starting', label: `正在启动 ${providerNames[job.runtime.provider]}`, since, active: true }
    // Only this device's own clock, and only after it heard this turn: a reload or another device's clock proves no silence.
    if (live && now - live.at >= QUIET_AFTER_MS) return { phase: 'quiet', label: '已超过 1 分钟没有新进展', since, active: false }
    return { phase: 'thinking', label: '思考中', since, active: true }
  }
  // Produced on its device, not synced here yet: the row hands over to the reply instead of leaving a gap.
  if (jobs.some((item) => inJobGroup('produced', item.state) && item.reply_message_id && !landed(item.reply_message_id) && landed(item.message_id))) {
    return { phase: 'landing', label: '正在取回回复', since: null, active: true }
  }
  const sending = pending.filter(awaitsDelivery).at(-1)
  if (sending) {
    // Nothing confirms a delivery while this device is cut off, so the row does not pretend to work on it. Only a message
    // still here is sent on reconnecting; it stays the send's own row, not a note under an older reply.
    if (connection === 'offline') {
      const kept = sending.delivery === 'saved' || sending.delivery === 'uploading'
      return { phase: 'sending', label: kept ? '本机已断线，重连后发送' : '本机已断线，重连后继续显示', since: null, active: false }
    }
    // The entry device taking it is not the bot's device having it yet.
    return sending.delivery === 'accepted' && sending.receipt?.stage !== 'entry_accepted'
      ? { phase: 'delivered', label: '已送达，等待处理', since: sending.created_at_ms, active: true }
      : { phase: 'sending', label: '正在确认送达', since: sending.created_at_ms, active: true }
  }
  // A job that already ended for it, replied or not, is the answer; nothing is still on its way.
  if (newestSent && Math.abs(now - newestSent.created_at_ms) < DELIVERED_GRACE_MS && !jobs.some((item) => item.message_id === newestSent.message_id)) {
    return { phase: 'delivered', label: '已送达，等待处理', since: newestSent.created_at_ms, active: true }
  }
  return null
}

/**
 * The bot's face: it thinks only while a turn works and sleeps while cut off, a send held back by this device's lost
 * connection included. `waiting` is not used: that face means the person must decide.
 */
export function presenceMood({ phase, active }: Pick<ReplyPresence, 'phase' | 'active'>): Mood {
  return phase === 'offline' || phase === 'unreachable' || phase === 'sending' && !active ? 'asleep'
    : phase === 'starting' || phase === 'thinking' || phase === 'tool' || phase === 'landing' ? 'thinking' : 'idle'
}

/** A change worth saying aloud; a tool starting or ending many times a turn is not. */
export const announced = (phase: ReplyPresence['phase']) => phase !== 'tool' && phase !== 'thinking' && phase !== 'starting' && phase !== 'landing'

/**
 * Whether a phase can change by the clock alone, so a screen needs to look again without any event: a sent message
 * about to stop counting as on its way, or a turn this device heard from that may go quiet.
 */
export function presenceTicks({ conversationId, newestSent, jobs, progress, now }: Pick<PresenceInput, 'conversationId' | 'newestSent' | 'jobs' | 'progress' | 'now'>): boolean {
  return Boolean(newestSent && Math.abs(now - newestSent.created_at_ms) < DELIVERED_GRACE_MS + 5_000 && !jobs.some((item) => item.message_id === newestSent.message_id))
    || jobs.some((item) => inJobGroup('replying', item.state)) && progress.some((item) => item.kind === 'manager' && item.conversation_id === conversationId)
}

/** What a streaming reply's own text does not show; the rest would repeat it. */
export const besideStream = (phase: ReplyPresence['phase']) => phase === 'tool' || phase === 'quiet' || phase === 'stopping' || phase === 'offline' || phase === 'unreachable'

/** The clock beside a presence label, or null while the wait is still short. */
export function presenceElapsed(presence: Pick<ReplyPresence, 'since'>, now: number): string | null {
  return presence.since != null && now - presence.since >= ELAPSED_AFTER_MS ? elapsedLabel(now - presence.since) : null
}

/** How long a finished reply took, from the message it answers; null for a quick one or an unknown start. */
export function replyDuration(sentAtMs: number | undefined, repliedAtMs: number): string | null {
  return sentAtMs != null && repliedAtMs - sentAtMs >= ELAPSED_AFTER_MS ? elapsedLabel(repliedAtMs - sentAtMs) : null
}
