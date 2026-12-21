import type { PendingMessage } from "../chat/types.ts"
import { providerNames, type ProviderId } from "../lib/node.ts"
import type { ContextProjection, InputReceipt, WorkspaceAssignment, WorkspaceTask, WorkspaceTaskAction } from "./types.ts"

function providerDisplayName(provider?: string): string | undefined {
  if (!provider) return undefined
  return provider in providerNames ? providerNames[provider as ProviderId] : provider
}

type ContextSourceKind = ContextProjection["sources"][number]["kind"]

/** Shared labels for the bounded context projection. Keep this exhaustive as protocol kinds grow. */
export const contextSourceLabels = {
  trigger: "本轮交代",
  message: "共享消息",
  work: "工作结果",
  dispatch: "工作指派",
  checkpoint: "历史摘要",
  handoff: "任务交接",
  memory: "持久记忆",
  question: "已知问题",
  attachment: "附件",
} satisfies Record<ContextSourceKind, string>

export function contextSourceSummary(sources: ContextProjection["sources"]) {
  const counts = new Map<string, number>()
  for (const { kind } of sources) counts.set(kind, (counts.get(kind) ?? 0) + 1)
  return Object.entries(contextSourceLabels).flatMap(([kind, label]) => {
    const count = counts.get(kind)
    return count ? [{ kind, label, count }] : []
  })
}

/** Pure semantic state for a workspace task. Renderers choose tone, icon and layout. */
type WorkspaceTaskStateDescriptor = {
  label: string
  attention: boolean
  active: boolean
  allowedActions: readonly WorkspaceTaskAction[]
}

const actionSets = {
  continue: ["continue", "defer", "cancel"] as const satisfies readonly WorkspaceTaskAction[],
  running: ["stop"] as const satisfies readonly WorkspaceTaskAction[],
  none: [] as const satisfies readonly WorkspaceTaskAction[],
} as const

/**
 * Every task state is listed here deliberately. A protocol state added later must update this
 * map before it can be presented by either client.
 */
export const workspaceTaskStateDescriptor = {
  not_started: { label: "未开始", attention: false, active: false, allowedActions: actionSets.continue },
  running: { label: "执行中", attention: false, active: true, allowedActions: actionSets.running },
  waiting_dependencies: { label: "等待依赖", attention: false, active: false, allowedActions: actionSets.continue },
  waiting_user: { label: "等待你决定", attention: true, active: false, allowedActions: actionSets.continue },
  update_pending: { label: "更新待承接", attention: true, active: false, allowedActions: actionSets.continue },
  stop_pending: { label: "停止待确认", attention: true, active: true, allowedActions: actionSets.none },
  needs_reconciliation: { label: "结果待确认", attention: true, active: false, allowedActions: actionSets.none },
  completed: { label: "已完成", attention: false, active: false, allowedActions: actionSets.none },
  cancelled: { label: "已取消", attention: false, active: false, allowedActions: actionSets.none },
  deferred: { label: "稍后处理", attention: false, active: false, allowedActions: actionSets.continue },
} satisfies Record<WorkspaceTask["state"], WorkspaceTaskStateDescriptor>

/** A task conversation waiting on the person: it counts in 待处理 and in its bot's 动态. */
/** Only these wait on the person; update_pending and stop_pending wait on the executor. */
export const taskNeedsPerson = (task: Pick<WorkspaceTask, "state">) => task.state === "waiting_user" || task.state === "needs_reconciliation"

/** Task conversations needing the person first, then unfinished ones, then completed or cancelled; newest first within each. */
export function byTaskUrgency<T extends Pick<WorkspaceTask, "state" | "updated_at_ms">>(tasks: readonly T[]): T[] {
  const rank = (task: T) => taskNeedsPerson(task) ? 0 : task.state === "completed" || task.state === "cancelled" ? 2 : 1
  return [...tasks].sort((a, b) => rank(a) - rank(b) || b.updated_at_ms - a.updated_at_ms)
}

export type WorkspaceTaskDagNode = {
  task: WorkspaceTask
  depth: number
  assignment?: WorkspaceAssignment
  dependencyTitles: string[]
  children: WorkspaceTaskDagNode[]
}

export type WorkspaceTaskDagSummary = {
  roots: WorkspaceTaskDagNode[]
  flat: WorkspaceTaskDagNode[]
  total: number
  completed: number
  running: number
  waitingDependencies: number
  waitingUser: number
  percent: number
}

/** Project workspace tasks and assignments into an ordered hierarchy with dependency titles and progress counts. */
export function buildTaskDag(
  tasks: readonly WorkspaceTask[],
  assignments: readonly WorkspaceAssignment[],
  rootTaskId?: string,
): WorkspaceTaskDagSummary {
  const scoped = rootTaskId ? tasks.filter((task) => task.root_task_id === rootTaskId) : [...tasks]
  const allById = new Map(tasks.map((task) => [task.task_id, task]))
  const byId = new Map(scoped.map((task) => [task.task_id, task]))
  const assignmentById = new Map(assignments.map((item) => [item.assignment_id, item]))
  const childrenByParent = new Map<string, WorkspaceTask[]>()
  const rootTasks: WorkspaceTask[] = []

  const ordered = [...scoped].sort((a, b) => a.created_at_ms - b.created_at_ms || a.task_id.localeCompare(b.task_id))
  for (const task of ordered) {
    if (task.parent_task_id && byId.has(task.parent_task_id)) {
      const list = childrenByParent.get(task.parent_task_id) ?? []
      list.push(task)
      childrenByParent.set(task.parent_task_id, list)
    } else {
      rootTasks.push(task)
    }
  }

  const visited = new Set<string>()
  const flat: WorkspaceTaskDagNode[] = []
  const buildNode = (task: WorkspaceTask, depth: number): WorkspaceTaskDagNode => {
    visited.add(task.task_id)
    const assignment = task.current_assignment ? assignmentById.get(task.current_assignment) : undefined
    const dependencyTitles = task.dependencies.map((id) => allById.get(id)?.title ?? id)
    const node: WorkspaceTaskDagNode = { task, depth, assignment, dependencyTitles, children: [] }
    flat.push(node)
    for (const child of childrenByParent.get(task.task_id) ?? []) {
      if (!visited.has(child.task_id)) node.children.push(buildNode(child, depth + 1))
    }
    return node
  }

  const roots = rootTasks.filter((task) => !visited.has(task.task_id)).map((task) => buildNode(task, 0))
  for (const task of ordered) {
    if (!visited.has(task.task_id)) roots.push(buildNode(task, 0))
  }

  const total = scoped.length
  const completed = scoped.filter((task) => task.state === "completed").length
  const running = scoped.filter((task) => task.state === "running" || task.state === "update_pending").length
  const waitingDependencies = scoped.filter((task) => task.state === "waiting_dependencies").length
  const waitingUser = scoped.filter((task) => task.state === "waiting_user" || task.state === "needs_reconciliation").length
  const percent = total > 0 ? Math.round((completed / total) * 100) : 0

  return { roots, flat, total, completed, running, waitingDependencies, waitingUser, percent }
}

/** Default heading for a task DAG panel, the same on web and mobile. */
export const taskDagDefaultTitle = "任务协作进度"

/** Progress line for a task DAG, the same on web and mobile. */
export function taskDagProgressSummary(dag: Pick<WorkspaceTaskDagSummary, "completed" | "total" | "running" | "waitingDependencies" | "waitingUser">): string {
  return [
    `已完成 ${dag.completed}/${dag.total}`,
    dag.running > 0 ? `执行中 ${dag.running}` : null,
    dag.waitingDependencies > 0 ? `等待依赖 ${dag.waitingDependencies}` : null,
    dag.waitingUser > 0 ? `待确认 ${dag.waitingUser}` : null,
  ].filter((part): part is string => part !== null).join(" · ")
}

/** Dependency titles under a DAG node. Do not merge into `workspaceTaskStateDescriptor.waiting_dependencies`. */
export function taskDagDependencyLine(titles: readonly string[]): string {
  return `依赖：${titles.join("、")}`
}

/** Owner, device and provider under a DAG node title. Missing bot stays named, so a stale assignment still reads. */
export function taskDagNodeSubtitle(input: { botName?: string; deviceName?: string; provider?: string }): string {
  const parts = [input.botName ?? "所属 Bot 未加载"]
  if (input.deviceName) parts.push(input.deviceName)
  const provider = providerDisplayName(input.provider)
  if (provider) parts.push(provider)
  return parts.join(" · ")
}

type NamedBot = { bot_id: string; name: string }

function channelCoordinatorLine(coordinatorBotId: string, bots: readonly NamedBot[]): string {
  return `默认协调 ${bots.find((bot) => bot.bot_id === coordinatorBotId)?.name ?? "Bot 未加载"}`
}

function channelMemberRoster(members: readonly string[], bots: readonly NamedBot[]): string {
  return members.map((id) => bots.find((bot) => bot.bot_id === id)?.name ?? id).join("、")
}

export function channelCoordinatorRoster(members: readonly string[], coordinatorBotId: string, bots: readonly NamedBot[]): string {
  return `${channelMemberRoster(members, bots)} · ${channelCoordinatorLine(coordinatorBotId, bots)}`
}

export function channelBotCountLine(count: number, coordinatorBotId: string, bots: readonly NamedBot[]): string {
  return `${count} 个 Bot · ${channelCoordinatorLine(coordinatorBotId, bots)}`
}

type InputStatusDescriptor = {
  label: string
  attention: boolean
  active: boolean
}

export const inputDeliveryDescriptor = {
  saved: { label: "本地已保存", attention: false, active: false },
  uploading: { label: "本地已保存，附件准备中", attention: false, active: true },
  submitting: { label: "正在发送给连接的设备", attention: false, active: true },
  accepted: { label: "连接的设备已接收", attention: false, active: false },
  unknown: { label: "是否送达尚未确认", attention: true, active: false },
} satisfies Record<PendingMessage["delivery"], InputStatusDescriptor>

export const inputReceiptDescriptor = {
  entry_accepted: { label: "连接的设备已接收", attention: false, active: false },
  owner_accepted: { label: "执行设备已接纳", attention: false, active: false },
  submitting: { label: "提交已登记，等待执行服务确认", attention: false, active: true },
  provider_accepted: { label: "执行服务已接受输入", attention: false, active: true },
  associated: { label: "已确认回合归属", attention: false, active: false },
  refused: { label: "已拒绝", attention: true, active: false },
  unknown: { label: "补充是否进入当前工作尚未确认", attention: true, active: false },
} satisfies Record<InputReceipt["stage"], InputStatusDescriptor>

export const deferredInputAlreadySubmitted = "这条输入可能已提交，只能查询当前结果。"

/** A deferred input can still be edited, released, moved or cancelled. */
export function deferredInputControllable(stage: string | undefined): boolean {
  return stage === "entry_accepted" || stage === "owner_accepted" || stage === "refused"
}

export function assertDeferredInputControllable(receipt: unknown): void {
  if (typeof receipt !== "object" || receipt === null || !("stage" in receipt) || !deferredInputControllable((receipt as { stage?: string }).stage)) {
    throw new Error(deferredInputAlreadySubmitted)
  }
}

/** Delivery is in flight or unknown, so the deferred-input controls stay locked. */
export function inputReceiptLocksDeferredControl(stage: string | undefined): boolean {
  return stage === "submitting" || stage === "provider_accepted" || stage === "associated" || stage === "unknown"
}

export function steeringSupplementReceiptLine(input: { id: string; actualTurnId?: string | null }): string {
  const turn = input.actualTurnId ? ` · 实际回合 ${input.actualTurnId}` : " · 回合归属尚未确认"
  return `补充 ${input.id} · ${inputReceiptDescriptor.provider_accepted.label}${turn}`
}

export function pendingInputLabel(pending: Pick<PendingMessage, "delivery" | "rejection_code" | "rejected" | "receipt">): string {
  const { delivery, receipt, rejected } = pending
  if (pending.rejection_code === "input_missing") return "这条输入的送达结果仍未确认"
  if (rejected) return `已拒绝 · ${rejected}`
  if (delivery === "unknown" && receipt?.stage === "refused" && receipt.retry_safe) return "重试请求待确认"
  return receipt ? inputReceiptDescriptor[receipt.stage].label : inputDeliveryDescriptor[delivery].label
}
