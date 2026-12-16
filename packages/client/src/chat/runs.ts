import { taskActive } from "../workspace/labels.ts"
import { scheduleTrigger } from "../workspace/bot-settings.ts"
import { inJobGroup, type ManagerJob, type Question, type SentBotMessage, type WorkCard, type WorkRecord } from "../workspace/types.ts"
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
  const byId = new Map<string, RunMessage>()
  const nonAssistantById = new Map<string, string>()
  const assistantByReplyTo = new Map<string, string>()
  const order = new Map<string, number>()
  for (let i = 0; i < messages.length; i += 1) {
    const message = messages[i]
    byId.set(message.message_id, message)
    order.set(message.message_id, i)
    if (message.role !== "assistant") {
      if (!nonAssistantById.has(message.message_id)) nonAssistantById.set(message.message_id, message.message_id)
    } else if (message.in_reply_to !== undefined && !assistantByReplyTo.has(message.in_reply_to)) {
      assistantByReplyTo.set(message.in_reply_to, message.message_id)
    }
  }
  const jobMessageByTrigger = new Map<string, string | undefined>()
  for (const job of jobs) {
    if (!jobMessageByTrigger.has(job.trigger)) jobMessageByTrigger.set(job.trigger, job.message_id)
  }
  const workTriggerById = new Map<string, string>()
  const worksBySession = new Map<string, W[]>()
  for (const work of works) {
    if (!workTriggerById.has(work.work_id)) workTriggerById.set(work.work_id, work.trigger)
    if (work.thread_id !== undefined) {
      const k1 = `${work.target_node}\0${work.thread_id}`
      const list = worksBySession.get(k1)
      if (list) list.push(work)
      else worksBySession.set(k1, [work])
    }
    if (work.thread !== undefined && work.thread !== work.thread_id) {
      const k2 = `${work.target_node}\0${work.thread}`
      const list = worksBySession.get(k2)
      if (list) list.push(work)
      else worksBySession.set(k2, [work])
    }
  }
  const questionById = new Map<string, Q>()
  for (const question of questions) {
    if (!questionById.has(question.question_id)) questionById.set(question.question_id, question)
  }

  const taskMsgCache = new Map<string, string | undefined>()
  const resolveTaskMessage = (startTrigger: string): string | undefined => {
    if (taskMsgCache.has(startTrigger)) return taskMsgCache.get(startTrigger)
    let trigger = startTrigger
    const path: string[] = []
    let result: string | undefined
    while (trigger) {
      if (taskMsgCache.has(trigger)) {
        result = taskMsgCache.get(trigger)
        break
      }
      // Revisiting a trigger before this walk finishes means the chain ends in a cycle.
      taskMsgCache.set(trigger, undefined)
      path.push(trigger)
      let messageId = jobMessageByTrigger.get(trigger)
      if (messageId === undefined && (trigger.startsWith("message:") || trigger.startsWith("bot_message:"))) {
        messageId = trigger.slice(trigger.indexOf(":") + 1)
      }
      if (messageId !== undefined) {
        const source = nonAssistantById.get(messageId)
        if (source !== undefined) { result = source; break }
      }
      if (scheduleTrigger(trigger)) {
        result = assistantByReplyTo.get(trigger)
        break
      }
      let workId: string | undefined
      if (trigger.startsWith("work:") || trigger.startsWith("task:")) {
        workId = trigger.slice(trigger.indexOf(":") + 1)
      }
      trigger = workId !== undefined ? (workTriggerById.get(workId) ?? "") : ""
    }
    for (const key of path) taskMsgCache.set(key, result)
    return result
  }

  const sourceOf = (trigger: string): string | RunQuestion | undefined => {
    const id = resolveTaskMessage(trigger)
    const source = id === undefined ? undefined : byId.get(id)
    if (source?.role !== "user") return undefined
    return source.answers ? questionById.get(source.answers) : source.message_id
  }
  const sessionOf = ({ about }: RunQuestion) => `${about.node}\0${about.session_id}`
  const uniqueQuestions = questionById.size === questions.length
  const needsQuestions = new Set<string>()
  const sessionMemo = new Map<string, string | undefined>()
  const questionMemo = new Map<string, string | undefined>()
  type AskFrame = { id: string; works: readonly W[]; index: number; single: string | undefined; hasAny: boolean; hitCycle: boolean }
  const recordVote = (frame: AskFrame, vote: string | undefined) => {
    if (!frame.hasAny) {
      frame.single = vote
      frame.hasAny = true
    } else if (vote !== frame.single) {
      frame.single = undefined
      frame.index = frame.works.length
    }
  }
  // Questions in one session see the same works. Unless sessions form a cycle,
  // answers within that session add no new sources and can all be skipped.
  const trace = (root: RunQuestion, bySession: boolean): string | undefined | null => {
    const memo = bySession ? sessionMemo : questionMemo
    const key = bySession ? sessionOf : (question: RunQuestion) => question.question_id
    const rootId = key(root)
    if (memo.has(rootId)) return memo.get(rootId)
    if (bySession && needsQuestions.has(rootId)) return null
    const stack: AskFrame[] = []
    const asking = new Set<string>()
    const push = (question: RunQuestion) => {
      const id = key(question)
      asking.add(id)
      stack.push({ id, works: worksBySession.get(sessionOf(question)) ?? [], index: 0, single: undefined, hasAny: false, hitCycle: false })
    }
    push(root)
    while (stack.length) {
      const frame = stack[stack.length - 1]
      if (frame.index < frame.works.length) {
        const source = sourceOf(frame.works[frame.index++].trigger)
        if (typeof source !== "object") {
          recordVote(frame, source)
          continue
        }
        const id = key(source)
        if (bySession && (needsQuestions.has(id) || (id !== frame.id && asking.has(id)))) {
          for (const active of asking) needsQuestions.add(active)
          return null
        }
        if (asking.has(id)) {
          if (!bySession) frame.hitCycle = true
        } else if (memo.has(id)) recordVote(frame, memo.get(id))
        else {
          // A cycle in one branch need not expand independent sessions into individual questions.
          const branch = !bySession && uniqueQuestions ? trace(source, true) : null
          if (branch === null) push(source)
          else recordVote(frame, branch)
        }
        continue
      }
      stack.pop()
      asking.delete(frame.id)
      // A cycle-free result only visited descendants that are themselves cached.
      if (!frame.hitCycle) memo.set(frame.id, frame.single)
      if (!stack.length) return frame.single
      const parent = stack[stack.length - 1]
      if (frame.hitCycle) parent.hitCycle = true
      recordVote(parent, frame.single)
    }
    return undefined
  }
  const asked = (question: RunQuestion) => {
    // Cross-session cycles and duplicate IDs need the original per-question path.
    if (uniqueQuestions) {
      const result = trace(question, true)
      if (result !== null) return result
    }
    return trace(question, false) ?? undefined
  }
  const known = new Map<string, string | undefined>()
  const requestOf = (trigger: string) => {
    if (!known.has(trigger)) {
      const source = sourceOf(trigger)
      known.set(trigger, typeof source === "object" ? asked(source) : source)
    }
    return known.get(trigger)
  }

  const runs = new Map<string, Run<W, S, Q>>()
  const runOf = (request: string | undefined) => {
    if (request === undefined) return undefined
    let run = runs.get(request)
    if (run) return run
    const message = byId.get(request)
    if (!message) return undefined
    const text = message.text.trim(), names = (message.attachments ?? []).map((file) => file.name).join("、")
    run = { message_id: message.message_id, text: text || names || "消息", files: !text && Boolean(names), created_at_ms: message.created_at_ms, works: [], sent: [], questions: [], active: false }
    runs.set(message.message_id, run)
    return run
  }
  const loose = { works: [] as W[], sent: [] as S[], questions: [] as Q[] }
  // The records come oldest first; walking them backwards lists the newest first.
  for (let i = works.length - 1; i >= 0; i -= 1) {
    const work = works[i]
    const run = runOf(requestOf(work.trigger))
    if (!run) { loose.works.push(work); continue }
    run.works.push(work)
    if (underWay(work)) run.active = true
  }
  for (let i = sent.length - 1; i >= 0; i -= 1) {
    const item = sent[i]
    ;(runOf(item.trigger ? requestOf(item.trigger) : undefined)?.sent ?? loose.sent).push(item)
  }
  for (let i = questions.length - 1; i >= 0; i -= 1) {
    const question = questions[i]
    ;(runOf(asked(question))?.questions ?? loose.questions).push(question)
  }
  // A request with nothing under it is no run, so a reply still under way only marks one that exists.
  for (const job of jobs) {
    const run = inJobGroup("unfinished", job.state) ? runs.get(requestOf(job.trigger) ?? "") : undefined
    if (run) run.active = true
  }
  return { runs: [...runs.values()].sort((left, right) => order.get(right.message_id)! - order.get(left.message_id)!), loose }
}
