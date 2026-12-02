import { recoveryCopy } from "../identity/copy.ts"
import type { ClientPrincipal, JoinRequest, PendingRecovery } from "../lib/node.ts"
import { failedWork, nodeName } from "./labels.ts"
import { botReadiness, workChecks } from "./model.ts"
import { taskNeedsPerson } from "./presentation.ts"
import { openQuestions, questionInboxDismissible, questionInboxKey } from "./questions.ts"
import { isSessionNotification, type BotRecord, type CoordinationCheck, type NodeInfo, type NotificationRecord, type OpenWork, type PendingCheck, type PendingMessage, type Question, type WorkspaceTask, type WriteStatus } from "./types.ts"

export type WriteCardKind = "read_only" | "forked" | "conflicts"

/** One thing waiting on the person. `done`: a question this device just answered, shown until the network's list drops it. */
export type InboxItem = { key: string; title: string; meta?: string } & (
  | { kind: "recovery" } | { kind: "rotate" }
  | { kind: "undelivered"; message: PendingMessage }
  | { kind: "write"; write: WriteCardKind }
  | { kind: "question"; question: Question; done: boolean }
  | { kind: "confirm"; check: PendingCheck }
  | { kind: "join"; join: JoinRequest }
  | { kind: "attention"; bot: BotRecord; notification: NotificationRecord }
  | { kind: "session"; bot: BotRecord; notification: NotificationRecord }
  | { kind: "failed"; work: OpenWork; bot: BotRecord }
  | { kind: "task"; task: WorkspaceTask }
  | { kind: "setup"; device: string | undefined }
)

/** The device and workspace state 待处理 reads, as both the web and the phone hold it. */
export type InboxSource = {
  device: {
    ready: { principal: ClientPrincipal; entry: { device_id: string } } | null
    joins: readonly JoinRequest[]; pendingRecovery: PendingRecovery | null; rotateHint: boolean
  }
  workspace: {
    writeState: WriteStatus; questions: readonly Question[]; answered: Readonly<Record<string, string>>
    dismissedQuestions?: ReadonlySet<string>
    openWorks: OpenWork[]; nodes: NodeInfo[]; data: { checks: CoordinationCheck[] } | null
    pendingMessages: readonly PendingMessage[]
    notifications: readonly NotificationRecord[]; ignoredNotifications: ReadonlySet<string>; bots: readonly BotRecord[]
    workspaceState: { tasks: readonly WorkspaceTask[] } | null
  }
}

/** Join requests a manager can still act on. */
export const openJoins = (device: InboxSource["device"]) =>
  device.ready?.principal.can_manage ? device.joins.filter((request) => request.status === "pending" || request.status === "confirming") : []

/**
 * Everything waiting on the person: write state, then every unanswered question urgent and newest first, then the rest.
 * Each work waiting for confirmation shows once, the works one unreachable device holds on one item; leftover processes
 * come from the open conversation only.
 */
export function inboxItems({ device, workspace }: InboxSource): InboxItem[] {
  const items: InboxItem[] = []
  const write = workspace.writeState
  if (device.pendingRecovery) items.push({ key: `recovery:${device.pendingRecovery.checkpoint}`, kind: "recovery", title: recoveryCopy.pending })
  if (device.rotateHint) items.push({ key: "rotate", kind: "rotate", title: "换个恢复密码" })
  if (write.state === "read_only") items.push({ key: "write:read_only", kind: "write", write: "read_only", title: "这个节点暂时只读" })
  if (write.state === "forked") items.push({ key: "write:forked", kind: "write", write: "forked", title: "这个节点的数据被复制过" })
  else if (write.conflicts.length) items.push({ key: "write:conflicts", kind: "write", write: "conflicts", title: "有设备的数据被复制过" })
  for (const question of openQuestions(workspace.questions)) if (!questionInboxDismissible(question) || !workspace.dismissedQuestions?.has(questionInboxKey(question.conversation_id, question.question_id))) items.push({
    key: `question:${question.question_id}`, kind: "question", question, title: question.text, meta: question.bot?.name, done: question.question_id in workspace.answered,
  })
  const checks = [...workChecks(workspace.openWorks, workspace.nodes), ...(workspace.data?.checks ?? []).map((check): PendingCheck => ({ kind: "process", check_id: check.check_id, detail: check.detail }))]
  for (const check of checks) items.push({ key: check.check_id, kind: "confirm", check, title: "待确认" })
  // The Node lists a failure until a later task ends, the bot replies after it or the person closes it.
  for (const work of workspace.openWorks) {
    const bot = workspace.bots.find((item) => item.conversation_id === work.conversation_id)
    if (bot && failedWork(work)) items.push({ key: `failed:${work.work_id}`, kind: "failed", work, bot, title: work.title || "任务没有完成", meta: nodeName(work.target_node, { nodes: workspace.nodes }) })
  }
  for (const task of workspace.workspaceState?.tasks ?? []) if (taskNeedsPerson(task)) items.push({
    key: `task:${task.task_id}`, kind: "task", task, title: task.title, meta: workspace.bots.find((bot) => bot.bot_id === task.owner_bot)?.name,
  })
  for (const message of workspace.pendingMessages.filter((item) => item.delivery === 'unknown' || item.rejected !== undefined || item.receipt?.stage === 'refused')) items.push({
    key: `undelivered:${message.message_id}`, kind: 'undelivered', message,
    title: message.rejected !== undefined || message.receipt?.stage === 'refused' ? '输入被拒绝' : '输入结果需要确认',
    meta: workspace.bots.find((bot) => bot.conversation_id === message.conversation_id)?.name,
  })
  for (const join of openJoins(device)) items.push({ key: `join:${join.join_id}`, kind: "join", join, title: `${join.name || "新设备"} 想加入` })
  for (const note of workspace.notifications) {
    if (note.kind === "manager_attention" && workspace.ignoredNotifications.has(note.notification_id)) continue
    const bot = workspace.bots.find((item) => item.conversation_id === note.conversation_id)
    if (!bot) continue
    if (note.kind === "manager_attention") items.push({ key: `attention:${note.notification_id}`, kind: "attention", bot, notification: note, title: note.text.trim() || "Bot 需要你看看", meta: bot.name })
    else if (isSessionNotification(note)) items.push({ key: `session:${note.notification_id}`, kind: "session", bot, notification: note, title: "接手了一个外部会话", meta: bot.name })
  }
  const unready = workspace.nodes.find((node) => botReadiness(node) === "needs_setup")
  // Only an admin, or this computer's own page, may set one up; elsewhere the item would lead nowhere.
  const canSetUp = device.ready?.principal.can_manage === true || device.ready?.principal.source === "local_session"
  // A device still starting may come up on its own, but it does not hide another one that needs setting up.
  const waiting = !unready && workspace.nodes.some((node) => botReadiness(node) === "starting")
  if (canSetUp && workspace.nodes.length && !waiting && !workspace.nodes.some((node) => (botReadiness(node) === "ready" || botReadiness(node) === "unverified"))) {
    items.push({ key: "setup", kind: "setup", device: unready?.device_id ?? device.ready?.entry.device_id, title: unready ? "运行 Bot 的设备需设置" : "设置运行 Bot 的设备" })
  }
  return items
}

/** What 待处理 counts: every item but a question this device already answered. */
export const waitingItems = (items: readonly InboxItem[]) => items.filter((item) => !(item.kind === "question" && item.done))

/** How every count of waiting items reads aloud, on both ends. */
export const waitingLabel = (count: number) => `${count} 件事等你决定`
