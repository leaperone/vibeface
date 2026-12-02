import type { PendingMessage } from "../chat/types.ts"
import type { ContextProjection, InputReceipt, WorkspaceTask, WorkspaceTaskAction } from "./types.ts"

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

export function pendingInputLabel(pending: Pick<PendingMessage, "delivery" | "rejection_code" | "rejected" | "receipt">): string {
  const { delivery, receipt, rejected } = pending
  if (pending.rejection_code === "input_missing") return "这条输入的送达结果仍未确认"
  if (rejected) return `已拒绝 · ${rejected}`
  if (delivery === "unknown" && receipt?.stage === "refused" && receipt.retry_safe) return "重试请求待确认"
  return receipt ? inputReceiptDescriptor[receipt.stage].label : inputDeliveryDescriptor[delivery].label
}
