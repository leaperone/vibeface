import { taskActive } from "../workspace/labels.ts"
import { inJobGroup, type ManagerJob, type Question, type SentBotMessage, type WorkCard, type WorkRecord } from "../workspace/types.ts"
import { taskMessage } from "./timeline.ts"
import type { TranscriptMessage } from "./types.ts"

type RunMessage = Pick<TranscriptMessage, "message_id" | "role" | "text" | "created_at_ms" | "in_reply_to" | "answers" | "attachments">
type RunWork = WorkCard & Pick<WorkRecord, "trigger">
/** `trigger`: the turn that sent it, once the record names one. */
type RunSent = Pick<SentBotMessage, "message_id"> & { trigger?: string }
type RunQuestion = Pick<Question, "question_id" | "about">

/**
 * What one request of the person turned into. `text`: the message, else its files' names, else 消息; `files`: it names files only.
 * `active`: a reply or a work of it is still under way.
 */
export type Run<W, S, Q> = { message_id: string; text: string; files: boolean; created_at_ms: number; works: W[]; sent: S[]; questions: Q[]; active: boolean }

/** A task the person may still hear from or has to settle: under way, asking, waiting on its children or on a confirmation. */
export const taskOpen = (state: string) => taskActive(state) || ["waiting", "awaiting_confirmation", "awaiting_children"].includes(state)

/** An ended run's outcome as one task state: a failure if any task failed, completed when all did, else interrupted or unknown. */
export function runOutcome(states: readonly string[]) {
  return states.find((state) => ["failed", "rejected", "dispatch_rejected"].includes(state))
    ?? (states.every((state) => state === "completed") ? "completed" : states.includes("interrupted") ? "interrupted" : "unknown")
}

/**
 * The works, messages to other bots and questions of a chat, each under the person's message that caused it; requests and every
 * list newest first. Only recorded links count: a work's trigger, followed through the works and answers before it; a question's
 * session, which is its work's; a sent message's trigger. What they do not lead back to one request stays in `loose`.
 * `underWay`: the work runs as the screen shows it, so one whose device went away or whose state went stale marks no run.
 */
export function requestRuns<W extends RunWork, S extends RunSent, Q extends RunQuestion>({ messages, works, sent, questions, jobs, underWay }: {
  messages: readonly RunMessage[]
  works: readonly W[]
  sent: readonly S[]
  questions: readonly Q[]
  jobs: readonly Pick<ManagerJob, "trigger" | "state" | "message_id">[]
  underWay: (work: W) => boolean
}): { runs: Run<W, S, Q>[]; loose: { works: W[]; sent: S[]; questions: Q[] } } {
  const byId = new Map(messages.map((message) => [message.message_id, message]))
  // `asking`: the questions being resolved. A work started by the answer to one of them cannot say where that question came from, so it reads null and is left out.
  const follow = (trigger: string, asking: readonly string[]): string | null | undefined => {
    const source = byId.get(taskMessage({ trigger, jobs, messages, works }) ?? "")
    if (source?.role !== "user") return undefined
    if (!source.answers) return source.message_id
    if (asking.includes(source.answers)) return null
    const question = questions.find((item) => item.question_id === source.answers)
    return question ? asked(question, [...asking, question.question_id]) : undefined
  }
  // Works share a session when one continues another, so a question belongs to a request only when all of them lead to it.
  const asked = (question: RunQuestion, asking: readonly string[]): string | undefined => {
    const requests = new Set<string | undefined>()
    for (const work of works) {
      if (work.target_node !== question.about.node || work.thread_id !== question.about.session_id && work.thread !== question.about.session_id) continue
      const request = follow(work.trigger, asking)
      if (request !== null) requests.add(request)
    }
    return requests.size === 1 ? [...requests][0] : undefined
  }
  const known = new Map<string, string | undefined>()
  const requestOf = (trigger: string) => {
    if (!known.has(trigger)) known.set(trigger, follow(trigger, []) ?? undefined)
    return known.get(trigger)
  }

  const runs = new Map<string, Run<W, S, Q>>()
  const runOf = (request: string | undefined) => {
    const message = byId.get(request ?? "")
    if (!message) return undefined
    let run = runs.get(message.message_id)
    const text = message.text.trim(), names = (message.attachments ?? []).map((file) => file.name).join("、")
    if (!run) runs.set(message.message_id, run = { message_id: message.message_id, text: text || names || "消息", files: !text && Boolean(names), created_at_ms: message.created_at_ms, works: [], sent: [], questions: [], active: false })
    return run
  }
  const loose = { works: [] as W[], sent: [] as S[], questions: [] as Q[] }
  // The records come oldest first; walking them backwards lists the newest first.
  for (const work of [...works].reverse()) {
    const run = runOf(requestOf(work.trigger))
    if (!run) { loose.works.push(work); continue }
    run.works.push(work)
    if (underWay(work)) run.active = true
  }
  for (const item of [...sent].reverse()) (runOf(item.trigger ? requestOf(item.trigger) : undefined)?.sent ?? loose.sent).push(item)
  for (const question of [...questions].reverse()) (runOf(asked(question, [question.question_id]))?.questions ?? loose.questions).push(question)
  // A request with nothing under it is no run, so a reply still under way only marks one that exists.
  for (const job of jobs) {
    const run = inJobGroup("unfinished", job.state) ? runs.get(requestOf(job.trigger) ?? "") : undefined
    if (run) run.active = true
  }
  const order = new Map(messages.map((message, index) => [message.message_id, index]))
  return { runs: [...runs.values()].sort((left, right) => order.get(right.message_id)! - order.get(left.message_id)!), loose }
}
