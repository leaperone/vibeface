import type { Mood } from '../avatar/face.ts'
import { providerNames } from '../lib/node.ts'
import type { LiveProgress } from '../lib/progress.ts'
import { elapsedLabel } from '../workspace/elapsed.ts'
import { chatTaskState, parseSummarySteps, queueHoldLabels, taskActive, taskStale } from '../workspace/labels.ts'
import { inJobGroup, type ManagerJob, type NodeInfo, type ProviderStage, type QueueHoldReason, type WorkCard, type WorkOutcome, type WorkPhase } from '../workspace/types.ts'
import type { PendingMessage } from './types.ts'

/**
 * What the bot is doing about the person's newest message, from the moment they send it until its reply is complete.
 * Every label states a recorded fact: the outbox's delivery, the job's queue hold or provider stage, a running tool,
 * a work handoff recap, or what this device has and has not heard.
 */
export type ReplyPresence = {
  phase:
    | 'sending'
    | 'forwarding'
    | 'delivered'
    | 'held'
    | 'starting'
    | 'thinking'
    | 'tool'
    | 'summarizing'
    | 'landing'
    | 'quiet'
    | 'stopping'
    | 'offline'
    | 'unreachable'
  label: string
  /** Optional calm reassurance when a wait stretches; omitted for quick replies. */
  hint?: string
  /** When the wait began, as the message records it; devices' clocks may differ, so the row never counts below zero. */
  since: number | null
  /** Progress is arriving or expected any moment, so the label may shimmer. */
  active: boolean
}

/** A running background task handed off by the bot, shown inline in the chat as a read-only status row. */
export type HandoffItem = {
  work_id: string
  title: string
  device: string
  state: string
  step: string
  active: boolean
  away: boolean
  stale: boolean
  since: number | null
}

export type HandoffSummary = {
  items: HandoffItem[]
  /** Calm reassurance shown under long-running or offline handoffs. */
  reassurance: string | null
  /** Whether a slow timer should keep checking until the reassurance threshold is reached. */
  needsClock: boolean
}

export const emptyHandoffs: HandoffSummary = { items: [], reassurance: null, needsClock: false }

/** A running turn this device heard from, then not for this long, is quiet rather than thinking. */
const QUIET_AFTER_MS = 60_000
/** The clock stays hidden for a wait shorter than this. */
const ELAPSED_AFTER_MS = 5_000
/** A sent message already in the history counts as awaiting its job for this long. */
const DELIVERED_GRACE_MS = 30_000
/** A delivery waiting longer than this reassures the person not to resend. */
const SLOW_DELIVERY_HINT_AFTER_MS = 12_000
/** An active turn or background handoff running longer than this invites the person to leave safely. */
const REASSURE_AFTER_MS = 20_000
/** Bridges the brief gap between a finished work and the bot's recap job appearing. */
const HANDOFF_RECAP_GRACE_MS = 12_000

const BACKGROUND_REASSURANCE = '后台处理中，可先离开，完成后会提醒'
const SLOW_DELIVERY_REASSURANCE = '设备响应稍慢，不用重发'
const OFFLINE_HANDOFF_REASSURANCE = '设备上线后会自动继续，不用重发'

/** The chat's own words for the holds a person meets there; the rest read as they do on the task pages. */
const holdLabels: Partial<Record<QueueHoldReason, string>> = {
  active_turn: '等上一条回复完成', steering_settlement: '等补充的话并入当前回复',
  backend_config_pending: '等当前回复完成后切换设置', earlier_input: '等前面的消息先发出',
}
/** Every step before the provider takes the turn; they pass too fast to name one by one. */
const starting: readonly ProviderStage[] = ['validate', 'install', 'launch', 'authentication', 'model_list', 'session_start', 'turn_start']
const toolLabels: Record<string, string> = {
  command: '正在运行命令', 'file change': '正在修改文件', 'web search': '正在联网搜索', codex: '正在交给 Codex',
  dispatch_work: '正在交接任务', track_work: '正在交接任务', message_bot: '正在联系其他 Bot',
  fetch_url: '正在读取网页', recall: '正在查阅记忆',
}
const workPhaseLabels: Record<WorkPhase, string> = {
  waiting: '等待目录空闲', started: '刚开始处理', running: '正在处理中', interrupting: '正在停止', finishing: '正在收尾',
}

type PresenceWork = Pick<WorkCard, 'work_id' | 'state' | 'outcome' | 'finished_at_ms' | 'dispatched_at_ms' | 'target'> & { trigger?: string }

type PresenceInput = {
  conversationId: string
  /** Sends of this conversation the history does not hold yet. */
  pending: readonly Pick<PendingMessage, 'message_id' | 'created_at_ms' | 'delivery' | 'rejected' | 'receipt'>[]
  /** The newest history message, when the person wrote it. */
  newestSent?: { message_id: string; created_at_ms: number } | null
  jobs: readonly Pick<ManagerJob, 'state' | 'hold_reason' | 'runtime' | 'message_id' | 'reply_message_id' | 'trigger'>[]
  progress: readonly LiveProgress[]
  /** Works of this conversation, used to bridge work completion into the bot's recap turn. */
  works?: readonly PresenceWork[]
  /** Timestamp of the newest assistant message in history, to know whether a finished work was already reported. */
  latestAssistantAt?: number | null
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
export function presenceOwnRow(presence: ReplyPresence | null, streaming: boolean): boolean {
  return presence != null && (!streaming || presence.phase === 'sending' || presence.phase === 'forwarding' || presence.phase === 'delivered' || presence.phase === 'held')
}

function backgroundHint(since: number | null, now: number): { hint: string } | Record<string, never> {
  return since != null && now - since >= REASSURE_AFTER_MS ? { hint: BACKGROUND_REASSURANCE } : {}
}

function slowDeliveryHint(since: number, now: number): { hint: string } | Record<string, never> {
  return now - since >= SLOW_DELIVERY_HINT_AFTER_MS ? { hint: SLOW_DELIVERY_REASSURANCE } : {}
}

function jobSince(
  job: Pick<ManagerJob, 'trigger' | 'message_id' | 'runtime'>,
  sentAt: ((message_id: string) => number | undefined) | undefined,
  works: readonly PresenceWork[] | undefined,
): number | null {
  const workTriggerId = job.trigger.startsWith('work:') ? job.trigger.slice(5) : null
  const workQuestion = job.trigger.startsWith('work_question:')
  const relatedWork = workTriggerId ? works?.find((item) => item.work_id === workTriggerId) : undefined
  return (job.message_id ? sentAt?.(job.message_id) : undefined) ?? relatedWork?.finished_at_ms ?? (workTriggerId || workQuestion ? job.runtime?.attempted_at_ms ?? null : null)
}

function recapLabel(outcome: WorkOutcome | null | undefined): string {
  if (outcome === 'completed') return '任务已完成，正在整理回复'
  if (outcome === 'failed') return '任务失败，正在整理回复'
  if (outcome === 'interrupted') return '任务已中断，正在整理回复'
  return '任务已结束，正在整理回复'
}

function reportsToMainChat(work: PresenceWork): boolean {
  if (work.trigger?.startsWith('task:') || work.trigger?.startsWith('assignment:')) return false
  if (work.target && work.target.kind !== 'bot_main' && work.target.kind !== 'routine') return false
  return true
}

function recentFinishedWork(
  works: readonly PresenceWork[] | undefined,
  jobs: readonly Pick<ManagerJob, 'trigger' | 'state'>[],
  latestAssistantAt: number | null | undefined,
  now: number,
): PresenceWork | undefined {
  if (!works?.length) return undefined
  for (let index = works.length - 1; index >= 0; index -= 1) {
    const work = works[index]
    if (!reportsToMainChat(work)) continue
    if (work.finished_at_ms == null || !work.outcome || work.outcome === 'rejected' || work.outcome === 'unverified') continue
    const age = now - work.finished_at_ms
    if (age < -5_000 || age >= HANDOFF_RECAP_GRACE_MS) continue
    if (latestAssistantAt != null && latestAssistantAt >= work.finished_at_ms) continue
    if (jobs.some((job) => job.trigger === `work:${work.work_id}`)) continue
    return work
  }
  return undefined
}

export function replyPresence({ conversationId, pending, newestSent, jobs, progress, works, latestAssistantAt, sentAt, connection, now }: PresenceInput): ReplyPresence | null {
  const landed = (id: string | undefined) => id !== undefined && sentAt(id) !== undefined
  const heardOf = (job: { trigger: string }) => progress.find((item) => item.kind === 'manager' && item.conversation_id === conversationId && item.trigger === job.trigger)
  // A job whose reply this device already shows is done here, whatever the scheduler snapshot still says.
  const unfinished = jobs.filter((job) => inJobGroup('unfinished', job.state) && !landed(job.reply_message_id))
  // The turn that holds the reply, not a message steered into it: the one heard from, else the one running.
  const turns = unfinished.filter((item) => inJobGroup('replying', item.state))
  const job = turns.find(heardOf) ?? turns.find((item) => item.state !== 'steering') ?? turns[0] ?? unfinished[0]
  if (job) {
    const workTriggerId = job.trigger.startsWith('work:') ? job.trigger.slice(5) : null
    const workQuestion = job.trigger.startsWith('work_question:')
    const since = jobSince(job, sentAt, works)
    if (unfinished.some((item) => item.state === 'cancelling')) return { phase: 'stopping', label: '正在停止', since: null, active: false }
    if (connection === 'offline') return { phase: 'offline', label: '本机已断线，重连后继续显示', since, active: false }
    if (connection === 'unreachable') return { phase: 'unreachable', label: 'Bot 所在设备暂时连不上', since, active: false }
    if (!inJobGroup('replying', job.state)) return { phase: 'held', label: job.hold_reason ? holdLabels[job.hold_reason] ?? queueHoldLabels[job.hold_reason] : '排队中', since, active: false }
    const live = heardOf(job)
    const hint = backgroundHint(since, now)
    const tool = live?.tools.at(-1)
    if (tool) return { phase: 'tool', label: toolLabels[tool.name] ?? '正在使用工具', ...hint, since, active: true }
    if (!live && job.runtime?.stage === 'compact') return { phase: 'starting', label: '正在整理上下文', ...hint, since, active: true }
    if (!live && job.runtime?.stage === 'handoff') return { phase: 'starting', label: '正在交接上下文', ...hint, since, active: true }
    if (!live && job.runtime?.stage === 'read_back') return { phase: 'starting', label: '正在确认进展', ...hint, since, active: true }
    if (!live && job.runtime?.stage === 'record') return { phase: 'landing', label: '正在整理回复', since, active: true }
    if (!live && job.runtime && starting.includes(job.runtime.stage)) return { phase: 'starting', label: `正在启动 ${providerNames[job.runtime.provider]}`, ...hint, since, active: true }
    // Only this device's own clock, and only after it heard this turn: a reload or another device's clock proves no silence.
    if (live && now - live.at >= QUIET_AFTER_MS) return { phase: 'quiet', label: '仍在处理，暂未收到新进展', hint: '可先离开，或查看动态', since, active: false }
    if (workTriggerId) {
      const relatedWork = works?.find((item) => item.work_id === workTriggerId)
      return { phase: 'summarizing', label: recapLabel(relatedWork?.outcome), ...hint, since, active: true }
    }
    if (workQuestion) return { phase: 'thinking', label: '正在处理任务提问', ...hint, since, active: true }
    return { phase: 'thinking', label: '思考中', ...hint, since, active: true }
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
    // The entry device taking it is not the bot's device having it yet; name the relay step so the wait feels alive.
    if (sending.delivery === 'accepted' && sending.receipt?.stage === 'entry_accepted') {
      return { phase: 'forwarding', label: '已收到，正转给负责设备', ...slowDeliveryHint(sending.created_at_ms, now), since: sending.created_at_ms, active: true }
    }
    return sending.delivery === 'accepted'
      ? { phase: 'delivered', label: '已送达，等待处理', ...slowDeliveryHint(sending.created_at_ms, now), since: sending.created_at_ms, active: true }
      : { phase: 'sending', label: '正在确认送达', since: sending.created_at_ms, active: true }
  }
  if (connection === 'online') {
    const recap = recentFinishedWork(works, jobs, latestAssistantAt, now)
    if (recap) return { phase: 'summarizing', label: recapLabel(recap.outcome), since: recap.finished_at_ms ?? null, active: true }
  }
  // A job that already ended for it, replied or not, is the answer; nothing is still on its way.
  if (newestSent && Math.abs(now - newestSent.created_at_ms) < DELIVERED_GRACE_MS && !jobs.some((item) => item.message_id === newestSent.message_id)) {
    return { phase: 'delivered', label: '已送达，等待处理', ...slowDeliveryHint(newestSent.created_at_ms, now), since: newestSent.created_at_ms, active: true }
  }
  return null
}

function shortLine(text: string, limit = 48): string {
  const first = text.split(/\r?\n/).map((line) => line.trim()).find(Boolean) ?? ''
  return first.length > limit ? `${first.slice(0, limit - 1)}…` : first
}

const stoppingStates = new Set(['interrupting', 'stop_waiting', 'stop_timed_out'])

function handoffStep(input: {
  work: Pick<WorkCard, 'work_id' | 'target_node' | 'summary' | 'phase'>
  state: string
  away: boolean
  stale: boolean
  progress: readonly LiveProgress[]
}): string {
  if (input.away) return '离线，上线后开始'
  if (input.stale) return '连接断开，重连后更新'
  if (input.state === 'dispatch_waiting') return '正在转交设备'
  if (input.state === 'accepted') return '已接收，准备开始'
  if (input.state === 'awaiting_children') return '等待子任务完成'
  if (stoppingStates.has(input.state)) return '正在停止'
  const live = input.progress.find((item) => item.kind === 'native' && item.work_id === input.work.work_id && item.target_node === input.work.target_node)
  const tool = live?.tools.at(-1)
  if (tool) return toolLabels[tool.name] ?? '正在使用工具'
  const steps = parseSummarySteps(input.work.summary)
  if (steps) {
    const current = steps.find((step) => step.state === 'current')
    if (current) return shortLine(current.text)
    const next = steps.find((step) => step.state === 'pending')
    if (next) return shortLine(next.text)
  } else {
    const summary = shortLine(input.work.summary)
    if (summary) return summary
  }
  if (input.work.phase && workPhaseLabels[input.work.phase]) return workPhaseLabels[input.work.phase]
  return '正在处理中'
}

/**
 * Active background works handed off by the bot, newest first.
 * Excludes works currently paused on a user question (already shown inline as QuestionCards) and finished works.
 */
export function activeHandoffs(input: {
  works: readonly WorkCard[]
  nodes: NodeInfo[]
  progress: readonly LiveProgress[]
  online: boolean
  /** Work IDs currently paused on an open question card in the chat. */
  askingWorkIds?: ReadonlySet<string>
  deviceName: (deviceId: string) => string
  now: number
}): HandoffSummary {
  const items: HandoffItem[] = []
  for (let index = input.works.length - 1; index >= 0; index -= 1) {
    const work = input.works[index]
    if (input.askingWorkIds?.has(work.work_id)) continue
    const state = chatTaskState(work, input.works, input.nodes)
    if (!taskActive(state) && state !== 'awaiting_children') continue
    const device = input.deviceName(work.target_node)
    const away = state === 'dispatch_waiting' && input.nodes.some((node) => node.device_id === work.target_node && !node.online)
    const stale = taskStale(state, input.online) || !input.online && state === 'awaiting_children'
    const active = taskActive(state) && !stoppingStates.has(state) && !stale && !away
    const step = handoffStep({ work, state, away, stale, progress: input.progress })
    items.push({
      work_id: work.work_id,
      title: work.title || '后台任务',
      device,
      state,
      step,
      active,
      away,
      stale,
      since: work.dispatched_at_ms ?? null,
    })
  }
  if (!items.length) return emptyHandoffs
  const hasAway = items.some((item) => item.away)
  const hasLongActive = items.some((item) => item.active && item.since != null && input.now - item.since >= REASSURE_AFTER_MS)
  // When this device itself is offline, each row already marks stale and the composer shows the offline bar; skip a third notice.
  const reassurance = !items.length || !input.online ? null
    : hasAway ? OFFLINE_HANDOFF_REASSURANCE
    : hasLongActive ? BACKGROUND_REASSURANCE
    : null
  const needsClock = input.online && items.some((item) => item.active && item.since != null && input.now - item.since >= -5_000 && input.now - item.since < REASSURE_AFTER_MS + 5_000)
  return { items, reassurance, needsClock }
}

/** Value equality for HandoffSummary so 5s clock ticks that change nothing preserve referential identity. */
export function handoffsEqual(left: HandoffSummary, right: HandoffSummary): boolean {
  if (left.reassurance !== right.reassurance || left.needsClock !== right.needsClock || left.items.length !== right.items.length) return false
  return left.items.every((item, index) => {
    const other = right.items[index]
    return item.work_id === other.work_id && item.title === other.title && item.device === other.device && item.state === other.state
      && item.step === other.step && item.active === other.active && item.away === other.away && item.stale === other.stale && item.since === other.since
  })
}

/**
 * The bot's face: it thinks only while a turn works and sleeps while cut off, a send held back by this device's lost
 * connection included. `waiting` is not used: that face means the person must decide.
 */
export function presenceMood({ phase, active }: Pick<ReplyPresence, 'phase' | 'active'>): Mood {
  return phase === 'offline' || phase === 'unreachable' || phase === 'sending' && !active ? 'asleep'
    : phase === 'starting' || phase === 'thinking' || phase === 'tool' || phase === 'summarizing' || phase === 'landing' ? 'thinking' : 'idle'
}

/** A change worth saying aloud; a tool starting or ending many times a turn is not. */
export const announced = (phase: ReplyPresence['phase']) => phase !== 'tool' && phase !== 'thinking' && phase !== 'starting' && phase !== 'landing'

/**
 * Whether a phase can change by the clock alone, so a screen needs to look again without any event: a sent message
 * about to show slow-delivery reassurance or stop counting as on its way, an active turn approaching background
 * reassurance or quiet, or a recently finished work bridging to its recap turn.
 */
export function presenceTicks({ conversationId, pending, newestSent, jobs, progress, works, latestAssistantAt, sentAt, now }: Pick<PresenceInput, 'conversationId' | 'newestSent' | 'jobs' | 'progress' | 'works' | 'latestAssistantAt' | 'now'> & { pending?: PresenceInput['pending']; sentAt?: PresenceInput['sentAt'] }): boolean {
  const landed = (id: string | undefined) => id !== undefined && sentAt?.(id) !== undefined
  if (pending?.some((item) => awaitsDelivery(item) && item.delivery === 'accepted' && now - item.created_at_ms >= -5_000 && now - item.created_at_ms < SLOW_DELIVERY_HINT_AFTER_MS + 5_000)) return true
  if (newestSent && Math.abs(now - newestSent.created_at_ms) < DELIVERED_GRACE_MS + 5_000 && !jobs.some((item) => item.message_id === newestSent.message_id)) return true
  const replying = jobs.filter((item) => inJobGroup('replying', item.state) && !landed(item.reply_message_id))
  if (replying.length) {
    if (progress.some((item) => item.kind === 'manager' && item.conversation_id === conversationId && now - item.at < QUIET_AFTER_MS + 5_000)) return true
    if (replying.some((item) => {
      const since = jobSince(item, sentAt, works)
      return since != null && now - since >= -5_000 && now - since < REASSURE_AFTER_MS + 5_000
    })) return true
  }
  return Boolean(recentFinishedWork(works, jobs, latestAssistantAt, now))
}

/** What a streaming reply's own text does not show; the rest would repeat it. */
export const besideStream = (phase: ReplyPresence['phase']) => phase === 'tool' || phase === 'quiet' || phase === 'stopping' || phase === 'offline' || phase === 'unreachable'

/** The clock beside a presence label, or null while the wait is still short. */
export function presenceElapsed(presence: Pick<ReplyPresence, 'since'>, now: number): string | null {
  return presence.since != null && now - presence.since >= ELAPSED_AFTER_MS ? elapsedLabel(now - presence.since) : null
}

/** Timestamp of the newest assistant message in a list, without relying on ES2023 Array.prototype.findLast. */
export function latestAssistantTime(messages: readonly { role: string; created_at_ms: number }[] | undefined): number | null {
  if (!messages?.length) return null
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    if (messages[index].role === 'assistant') return messages[index].created_at_ms
  }
  return null
}

/** How long a finished reply took, from the message it answers; null for a quick one or an unknown start. */
export function replyDuration(sentAtMs: number | undefined, repliedAtMs: number): string | null {
  return sentAtMs != null && repliedAtMs - sentAtMs >= ELAPSED_AFTER_MS ? elapsedLabel(repliedAtMs - sentAtMs) : null
}
