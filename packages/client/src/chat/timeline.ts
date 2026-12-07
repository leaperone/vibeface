import { placeByTime } from "../workspace/questions.ts"
import { inJobGroup, type ManagerJob, type NotificationRecord, type WorkRecord } from "../workspace/types.ts"
import { scheduleTrigger } from "../workspace/bot-settings.ts"
import type { TranscriptMessage } from "./types.ts"

type Ordered = Pick<TranscriptMessage, "message_id" | "role" | "in_reply_to" | "created_at_ms" | "rank">

/** A streamed reply and a stored one are the same reply when either is the start of the other; either side may be a few characters ahead. */
export function sameReplyText(a: string, b: string) {
  const left = a.trim(), right = b.trim()
  return left !== '' && right !== '' && (left.startsWith(right) || right.startsWith(left))
}

/** A live stream gives way once its job is no longer streaming, or once history already holds its reply. */
export function streamReplaced(
  jobs: readonly Pick<ManagerJob, "trigger" | "state" | "reply_message_id">[],
  messages: readonly { message_id: string }[],
  trigger: string,
) {
  return jobs.some((job) => job.trigger === trigger && (!inJobGroup('streaming', job.state) || Boolean(job.reply_message_id && messages.some((message) => message.message_id === job.reply_message_id))))
}

/** The outcome each message got when it was taken into a running reply. */
export function mergedOutcomes(jobs: readonly Pick<ManagerJob, "message_id" | "state" | "outcome">[]) {
  return new Map(jobs.flatMap((job) => job.state === 'steered' && job.message_id ? [[job.message_id, job.outcome] as const] : []))
}

/** Reply turns that failed or were rejected without a reply of their own in the history, by the shown message they answered. */
export function unrepliedFailures<J extends Pick<ManagerJob, "message_id" | "reply_message_id" | "state">>(jobs: readonly J[], messages: readonly { message_id: string }[]) {
  const shown = new Set<string>()
  for (const message of messages) shown.add(message.message_id)
  const failures = new Map<string, J[]>()
  for (const job of jobs) {
    if ((job.state === 'failed' || job.state === 'rejected') && job.message_id && shown.has(job.message_id) && !shown.has(job.reply_message_id ?? '')) {
      const list = failures.get(job.message_id)
      if (list) list.push(job)
      else failures.set(job.message_id, [job])
    }
  }
  return failures
}

/** The person's messages a running reply holds: waiting behind it, or being taken into it. None while no reply runs. */
export function heldMessages(jobs: readonly Pick<ManagerJob, "message_id" | "state">[]) {
  const held = new Map<string, 'queued' | 'merging'>()
  if (!jobs.some((job) => inJobGroup('replying', job.state))) return held
  for (const job of jobs) if (job.message_id && inJobGroup('held', job.state)) held.set(job.message_id, job.state === 'steering' || held.get(job.message_id) === 'merging' ? 'merging' : 'queued')
  return held
}

/** The Node's order, the same on every device; a message without a rank yet keeps its place after the ranked ones. */
export function byRank<T extends Pick<TranscriptMessage, "rank">>(messages: readonly T[]): T[] {
  return [...messages].sort((a, b) => a.rank === b.rank ? 0 : a.rank === undefined ? 1 : b.rank === undefined ? -1 : a.rank < b.rank ? -1 : 1)
}

/**
 * A message's first reply follows it, even when the person wrote again before that reply finished. A later reply to
 * the same message, such as a task's report, stays where it was written. A `joined` message went into the reply then
 * running, so it sits before that reply, after the message it answers.
 */
export function threadReplies<T extends Pick<TranscriptMessage, "message_id" | "role" | "in_reply_to">>(messages: readonly T[], joined: { has(id: string): boolean } = new Set()): T[] {
  const ids = new Set<string>()
  for (const message of messages) ids.add(message.message_id)
  const first = new Map<string, T>(), merged = new Map<string, T[]>(), moved = new Set<string>()
  let head: string | null = null
  for (const message of messages) {
    const to = message.role === "assistant" && message.in_reply_to !== undefined && ids.has(message.in_reply_to) ? message.in_reply_to : null
    if (to) { if (!first.has(to)) { first.set(to, message); moved.add(message.message_id) } }
    else if (head && joined.has(message.message_id)) {
      const list = merged.get(head)
      if (list) list.push(message)
      else merged.set(head, [message])
      moved.add(message.message_id)
    } else head = message.message_id
  }
  const out: T[] = []
  for (const message of messages) {
    if (moved.has(message.message_id)) continue
    out.push(message)
    const joinedItems = merged.get(message.message_id)
    if (joinedItems) {
      for (const item of joinedItems) {
        out.push(item)
        const itemReply = first.get(item.message_id)
        if (itemReply) out.push(itemReply)
      }
    }
    const msgReply = first.get(message.message_id)
    if (msgReply) out.push(msgReply)
  }
  return out
}

/**
 * What a chat shows, in the order every device shows it: messages by rank with replies threaded, and each aside
 * (a question, hand-off or message to another bot) before the first message written after it, or in `rest` at the end.
 */
export function chatTimeline<M extends Ordered, A extends { created_at_ms: number }>(messages: readonly M[], asides: readonly A[] = [], joined: { has(id: string): boolean } = new Set()) {
  const ranked = byRank(messages)
  return { messages: threadReplies(ranked, joined), ...placeByTime(ranked, asides) }
}

/** Follow recorded triggers to a visible originating message; missing roots and cycles stay in task history. */
export function taskMessage({ trigger, jobs, messages, works }: {
  trigger: string
  jobs: readonly Pick<ManagerJob, "trigger" | "message_id">[]
  messages: readonly Pick<TranscriptMessage, "message_id" | "role" | "in_reply_to">[]
  works: readonly Pick<WorkRecord, "work_id" | "trigger">[]
}): string | undefined {
  const seen = new Set<string>()
  while (trigger && !seen.has(trigger)) {
    seen.add(trigger)
    const job = jobs.find((item) => item.trigger === trigger)
    const messageId = job?.message_id ?? (/^(message|bot_message):/.test(trigger) ? trigger.slice(trigger.indexOf(":") + 1) : undefined)
    const source = messages.find((message) => message.message_id === messageId && message.role !== "assistant")
    if (source) return source.message_id
    if (scheduleTrigger(trigger)) return messages.find((message) => message.role === "assistant" && message.in_reply_to === trigger)?.message_id
    const workId = /^(work|task):/.test(trigger) ? trigger.slice(trigger.indexOf(":") + 1) : undefined
    trigger = works.find((work) => work.work_id === workId)?.trigger ?? ""
  }
  return undefined
}

const pad = (value: number) => String(value).padStart(2, "0")

/** Today the time only, this year the date too, older ones the year as well. */
export function messageTime(at: number, now: number): string {
  const date = new Date(at), today = new Date(now)
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`
  if (date.toDateString() === today.toDateString()) return clock
  if (date.getFullYear() === today.getFullYear()) return `${date.getMonth() + 1}月${date.getDate()}日 ${clock}`
  return `${date.getFullYear()}/${date.getMonth() + 1}/${date.getDate()} ${clock}`
}

/** One time per minute: under the last of the messages that follow each other within it, in the order shown. */
export function messageTimes(messages: readonly Pick<TranscriptMessage, "message_id" | "created_at_ms">[], now: number): Map<string, string> {
  const times = new Map<string, string>()
  messages.forEach((message, index) => {
    const next = messages[index + 1]
    if (!next || Math.floor(next.created_at_ms / 60_000) !== Math.floor(message.created_at_ms / 60_000)) times.set(message.message_id, messageTime(message.created_at_ms, now))
  })
  return times
}

/**
 * Where 新消息 starts: the first, in the order shown, of the replies that were unread when the chat came on screen
 * (`fresh`, by event hash) and the asides still `waiting` on the person that were there then; one asked while the chat
 * is open is seen as it arrives.
 */
export function firstUnread<M extends Pick<TranscriptMessage, "message_id" | "event_hash">, A>(
  timeline: { messages: readonly M[]; before: ReadonlyMap<string, readonly A[]>; rest: readonly A[] }, fresh: ReadonlySet<string>, waiting: (aside: A) => boolean,
): M | A | undefined {
  for (const message of timeline.messages) {
    const aside = timeline.before.get(message.message_id)?.find(waiting)
    if (aside) return aside
    if (fresh.has(message.event_hash)) return message
  }
  return timeline.rest.find(waiting)
}

/** A bot's reply, or another bot's message, this device has not read; its notification ID is the hash of the event that wrote the message. */
export const unreadReply = (notification: Pick<NotificationRecord, "kind">) => ["manager_response", "manager_attention", "bot_message"].includes(notification.kind)

/**
 * What a chat's badge counts, per conversation: replies and waiting questions this device has not read. `waiting` holds
 * the `question:<id>` focus of each question still open, so a settled one's leftover notice adds nothing. A finished
 * task reports through a reply, so its own notification adds nothing either.
 */
export function unreadCounts(notifications: readonly NotificationRecord[], waiting: ReadonlySet<string>): Record<string, number> {
  const counts: Record<string, number> = {}
  for (const item of notifications) {
    if (unreadReply(item) || item.kind === "question" && item.focus !== undefined && waiting.has(item.focus)) counts[item.conversation_id] = (counts[item.conversation_id] ?? 0) + 1
  }
  return counts
}
