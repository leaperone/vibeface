import type { TranscriptMessage } from "../chat/types.ts"
import type { BotRecord, NodeInfo, OpenWork, Question, WorkCard, WorkRecord } from "./types.ts"

/** Each question has one answer ID, so the web, Grok and every retry write the same message. */
export const answerId = (questionId: string) => `a-${questionId}`

/** Stable key for the private, network-synchronised 待处理 receipt. */
export const questionInboxKey = (conversationId: string, questionId: string) => JSON.stringify([conversationId, questionId])

/** The message the Node writes for an answer, exactly as this browser signs it. */
export function answerBody(questionId: string, text: string) {
  return { type: "message_posted", message_id: answerId(questionId), role: "user", text, report_results: true, answers: questionId }
}

/**
 * What a settled question shows. `standing`: the answer the network holds. `mine`: what this device answered.
 * `author` wrote the standing answer and `self` is this device, so a card mounted later still tells another device's answer from its own.
 * `elsewhere`: another device answered. `beaten`: this device answered too and the other side's text won, which the card warns about
 * instead of letting the person's text vanish.
 */
export function settledAnswer(standing: string | undefined, mine: string | undefined, author?: string, self?: string) {
  const text = standing ?? mine
  if (text === undefined) return undefined
  const beaten = standing !== undefined && mine !== undefined && standing !== mine
  const other = standing !== undefined && author !== undefined && self !== undefined && author !== self
  return { text, elsewhere: beaten || other, beaten }
}

/** The first non-empty line asks for the decision; the rest keeps its paragraphs. */
export function questionParts(text: string) {
  const [ask = "", ...lines] = text.trim().split(/\r?\n/)
  return { ask: ask.trim(), detail: lines.join("\n").trim() }
}

/** An answer that turns the request down, so it reads as refused, not agreed. */
export const declined = (answer: string) => /^(拒绝|不允许|不同意|不行|不要|否|取消)|^(deny|decline|no)\b/i.test(answer.trim())
/** The answer the person sends to set a question aside; the Bot drops it and the card folds like any answer. */
export const ignoredAnswer = "忽略"
/** How a settled answer reads: a bare refusal says only that; a refusal with words keeps them. */
export const answerLabel = (answer: string) => answer.trim() === ignoredAnswer ? "已忽略" : declined(answer) ? /^(拒绝|不允许|不同意|不行|不要|否|取消|deny|decline|no)$/i.test(answer.trim()) ? "已拒绝" : `已拒绝 · ${answer}` : `已回答 · ${answer}`

/** A request held for the person's approval: the Node answers it with its own actions, and any other answer declines it. */
export const heldApproval = (question: Pick<Question, "about" | "choices">) => question.about.request_id !== undefined
  && question.choices.some((choice) => choice.action === "allow_once" || choice.action === "deny")

/** What a held approval's card says about its answers, the same on every screen; none when it cannot be allowed at all. */
export const approvalNote = (question: Pick<Question, "about" | "choices">) => heldApproval(question) && question.choices.some((choice) => choice.action === "allow_once")
  ? "只允许这一次；自己写回答或直接发新消息都算拒绝。" : null

/** An answer as the person reads it: an approval's own action by its name, anything else as written. */
export function answerText(question: Pick<Question, "choices">, answer: string) {
  const action = question.choices.find((choice) => choice.label === answer)?.action
  return action === "allow_once" ? "允许本次" : action === "deny" ? "拒绝" : answer
}

/** What a settled card says and which mark it takes. On a held approval the person's own words decline it, so they read as a refusal. */
export function settledLabel(question: Pick<Question, "about" | "choices">, answer: string): { label: string; mark: "ignored" | "declined" | "answered" } {
  if (answer.trim() === ignoredAnswer) return { label: "已忽略", mark: "ignored" }
  if (heldApproval(question) && !question.choices.some((choice) => choice.label === answer)) return { label: `已拒绝 · ${answer}`, mark: "declined" }
  const text = answerText(question, answer)
  return { label: answerLabel(text), mark: declined(text) ? "declined" : "answered" }
}

/** Nobody answered it and the device that asked did not close it. */
export const questionOpen = (question: Question) => question.answer === null && question.closed === null

/** Only ordinary questions can be removed from the list without changing the chat or request state. */
export const questionInboxDismissible = (question: Question) => questionOpen(question)
  && question.about.request_id === undefined
  && question.attention?.kind !== 'approval'
  && question.attention?.kind !== 'browser_takeover'
  && question.choices.every((choice) => choice.action === undefined)

/** Still waiting on the person: open, and answered neither from this device (`answered`) nor in the chat (`folded`). */
export const awaitsAnswer = (question: Question, answered: Readonly<Record<string, string>>, folded?: ReadonlyMap<string, string>) =>
  questionOpen(question) && !(question.question_id in answered) && !folded?.has(question.question_id)

/** Only an unfinished work on this conversation, device and session can wait on the request. */
export function workApproval({ work, conversationId, questions, answered }: { work: WorkCard; conversationId: string; questions: readonly Question[]; answered: Readonly<Record<string, string>> }): Question | undefined {
  if (work.outcome || work.state === "finished" || !work.thread_id) return undefined
  return questions.find((question) => question.conversation_id === conversationId && question.about.node === work.target_node
    && question.about.session_id === work.thread_id && question.about.request_id && awaitsAnswer(question, answered))
}

/**
 * What a question card shows under its text, the same on every screen. `approval`: a held App Server request, read as 需要你同意.
 * `task`: the running task that request holds, to link to. `local`: asked by `entry`, the device this screen goes through, which the card leaves unnamed.
 */
export function questionMeta(question: Question, works: readonly OpenWork[], bots: readonly Pick<BotRecord, "bot_id" | "conversation_id">[], entry: string | undefined) {
  const approval = question.attention?.kind === "approval" || Boolean(question.about.request_id)
  const work = approval ? works.find((item) => item.thread_id === question.about.session_id && !item.outcome) : undefined
  const bot = work && bots.find((item) => item.conversation_id === work.conversation_id)
  return { approval, task: work && bot ? { bot_id: bot.bot_id, work_id: work.work_id, title: work.title || "任务" } : null, local: question.about.node === entry }
}

/** The task an approval held, by title, for its answered line; any work on its session counts, finished or not, the latest first. */
export function approvalTask(question: Question, works: readonly Pick<WorkRecord, "thread_id" | "title">[]): string | null {
  const work = question.about.request_id ? [...works].reverse().find((item) => item.thread_id === question.about.session_id) : undefined
  return work ? work.title || "任务" : null
}

/** What 待处理 lists: open questions, urgent ones first, then newest first. */
export function openQuestions(questions: readonly Question[]): Question[] {
  const urgent = (question: Question) => question.severity === "urgent" ? 0 : 1
  return questions.filter(questionOpen).sort((a, b) => urgent(a) - urgent(b) || b.created_at_ms - a.created_at_ms)
}

/**
 * An answer is a user message, shown inside its question instead of as a bubble.
 * `answers`: question ID to the answer text. `hidden`: messages answering a question on screen.
 */
export function foldAnswers(messages: readonly Pick<TranscriptMessage, "message_id" | "text" | "answers">[], questions: readonly Question[]) {
  const answers = new Map<string, string>(), hidden = new Set<string>(), questionIds = new Set<string>()
  for (const question of questions) {
    questionIds.add(question.question_id)
    if (question.answer) answers.set(question.question_id, question.answer.text)
  }
  for (const message of messages) {
    const asked = message.answers
    if (!asked || !questionIds.has(asked)) continue
    hidden.add(message.message_id)
    if (!answers.has(asked)) answers.set(asked, message.text)
  }
  return { answers, hidden }
}

/** Each item goes right before the first message written after it; items newer than every message are `rest`, oldest first. */
export function placeByTime<T extends { created_at_ms: number }>(messages: readonly Pick<TranscriptMessage, "message_id" | "created_at_ms">[], items: readonly T[]) {
  const before = new Map<string, T[]>(), rest: T[] = []
  let index = 0
  for (const item of [...items].sort((a, b) => a.created_at_ms - b.created_at_ms)) {
    // Items go oldest first, so the first message written after one is never before the previous item's.
    while (index < messages.length && messages[index].created_at_ms <= item.created_at_ms) index += 1
    const next = messages[index]
    if (!next) rest.push(item)
    else if (before.has(next.message_id)) before.get(next.message_id)?.push(item)
    else before.set(next.message_id, [item])
  }
  return { before, rest }
}

export const projectName = (cwd: string) => cwd.replace(/[\\/]+$/, "").split(/[\\/]/).pop() || cwd

/**
 * A question's or session's folder: `name` its last segment, `path` in full. A device shares that folder as `workspace-N/…`, its
 * N-th folder counted from 1, so the full path stays off shared records; the folders it lists to every device turn it back.
 */
export function sharedProject(cwd: string, node: string, nodes: readonly Pick<NodeInfo, "device_id" | "capabilities">[]) {
  const [, index, rest] = /^workspace-(\d+)(?:[\\/](.*))?$/.exec(cwd) ?? []
  const root = index ? nodes.find((item) => item.device_id === node)?.capabilities?.roots[Number(index) - 1] : undefined
  const path = root ? rest ? `${root.replace(/[\\/]+$/, "")}/${rest}` : root : cwd
  return { name: projectName(path), path }
}

export function attentionLabel(question: Pick<Question, 'attention'>): string {
  switch (question.attention?.kind) {
    case 'approval': return '需要你同意'
    case 'browser_takeover': return '需要接管浏览器'
    case 'question': case undefined: return '需要你回答'
  }
}

/** Finish the takeover on the running device, then come back to the card. */
export const browserTakeoverHint = '请在运行设备的浏览器中完成操作，确认结果后再回来回答。'

/** Question-card delivery, free-answer, and task-link copy shared by web and mobile. */
export const questionCardCopy = {
  sending: '正在发送',
  undelivered: '没确认送达',
  retry: '再试',
  expired: '已失效',
  yourAnswer: '你的回答',
  orWrite: '或者自己写回答',
  writeAnswer: '写下你的回答',
  sendAnswer: '发送回答',
  openTask: '打开所属任务',
  answeredElsewhere: (text: string) => `已由另一端回答：${text}`,
  recommended: '推荐',
  highRisk: '高风险',
  mediumRisk: '中风险',
} as const

/** Deep-link to a question that is not on screen yet: still catching up, or already gone from this work. */
export const questionFocusSyncPending = "最近记录尚未同步完，原问题状态待确认。"
export const questionFocusGoneInWork = "原问题已不在这个工作的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。"
export function questionFocusGoneInScope(channel: boolean): string {
  return `原问题已不在当前${channel ? "频道" : "任务"}的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。`
}

/**
 * The words around ignoring many questions at once: the button, its second press, and the consequence said beside it.
 * 忽略 declines an approval the Node still holds, so the person is told how many approvals are among them first.
 */
export function bulkIgnoreLabels(questions: readonly Question[]) {
  const approvals = questions.filter(heldApproval).length
  return {
    ask: `全部忽略（${questions.length}）`,
    confirm: `确认忽略 ${questions.length} 个`,
    consequence: approvals ? `其中 ${approvals} 个审批会被拒绝，忽略后不能撤回。` : "忽略后不能撤回。",
  }
}

/** A second press this soon after the first is the same click or tap, not a decision. */
export const bulkIgnoreConfirmAfterMs = 400

/** How a bulk ignore ended, in one line: what was ignored, what had already lost its request, what is left to retry. */
export function bulkIgnoreSummary({ ignored, closed, failed }: { ignored: number; closed: number; failed: number }): string {
  const parts = [ignored ? `已忽略 ${ignored} 个问题` : "", closed ? `${closed} 个已失效，已关闭` : "", failed ? `${failed} 个没成功，可以再试一次` : ""].filter(Boolean)
  return `${parts.join("，") || "没有需要忽略的问题"}。`
}

/** The unread notices of these questions, so marking a list read also marks the cards in it seen. */
export function questionNoticeIds(notifications: readonly { notification_id: string; kind: string; focus?: string }[], questions: readonly Question[]): string[] {
  const asked = new Set(questions.map((question) => `question:${question.question_id}`))
  return notifications.filter((item) => item.kind === "question" && item.focus !== undefined && asked.has(item.focus)).map((item) => item.notification_id)
}
