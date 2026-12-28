import { type MembershipView } from "../lib/node.ts"
import { confirmReason } from "./model.ts"
import type { NodeInfo, QueueHoldReason, WorkCard } from "./types.ts"

export const queueHoldLabels: Record<QueueHoldReason, string> = {
  active_turn: '等待当前回合结束', steering_settlement: '等待补充消息结清', provider_serial: '等待 AI 空闲',
  task_limit: '等待 Bot 任务名额', machine_slot: '等待设备运行名额', pending_check: '等待确认上一轮结果',
  backend_config_pending: '等待当前 AI 回合结束后切换配置', budget_exhausted: '等待每日自动回合额度恢复',
  attachment_preparation: '正在准备附件', earlier_input: '等待此目标前面的输入先发送',
  resource_conflict: '等待正在使用的工作目录释放', start_retry: '启动没成功，稍后自动重试',
}

type NodeNameLookup = {
  nodes?: readonly NodeInfo[]
  directory?: MembershipView | null
}

export function nodeName(
  id: string | undefined,
  lookup?: NodeNameLookup,
  fallback?: string,
) {
  if (!id) return "未知设备"
  const node = lookup?.nodes?.find((item) => item.device_id === id)
  if (node?.name) return node.name
  const member = lookup?.directory?.members.find((item) => item.device_id === id)
  if (member?.name) return member.name
  if (node?.local) return "本机"
  return fallback ?? "另一台设备"
}

function isLoopback(address: string) {
  try { return ["localhost", "127.0.0.1", "[::1]"].includes(new URL(address).hostname) } catch { return false }
}

/** Short display name for an access address. */
export function addressName(address: string) {
  if (isLoopback(address)) return "这个节点"
  try { return new URL(address).hostname } catch { return address }
}

/**
 * The connected computer's name for the connection capsule. A member reads it from the directory; until the directory
 * lists that computer it is `null`, since the computer's own name may predate its join. Before joining, its own name.
 */
export function entryLabel(input: { joined: boolean; directory: Pick<MembershipView, "members"> | null | undefined; entryId: string | undefined; ownName: string | undefined; address: string }): string | null {
  const member = input.directory?.members.find((item) => item.device_id === input.entryId)?.name
  if (member) return member
  return input.joined ? null : input.ownName || addressName(input.address)
}

/** Joins and members carry only node or client, so a client named like a tablet or a phone counts as one, everywhere it shows. */
export type DeviceForm = "computer" | "tablet" | "phone" | "browser"
export const deviceForm = (kind: "node" | "client", name: string): DeviceForm =>
  kind === "node" ? "computer" : /ipad|tablet|平板/i.test(name) ? "tablet" : /iphone|android|phone|手机/i.test(name) ? "phone" : "browser"
export const formName: Record<DeviceForm, string> = { computer: "节点", tablet: "平板", phone: "手机", browser: "浏览器" }

/**
 * A computer's reachability as the Node reports it; `entry` marks the computer this device connects through, online
 * before that read. Another browser or phone has none: only the Node it happens to be connected to would know; `self`,
 * the device in hand, is online while its connection is. While this device is offline the last report is stale: the
 * computer it lost reads offline, the others unknown.
 */
export const deviceOnline = (kind: "node" | "client", node: Pick<NodeInfo, "online"> | undefined, entry: boolean, connected: boolean, self = false) =>
  kind !== "node" ? (self ? connected : undefined) : !connected ? (entry ? false : undefined) : node?.online ?? entry
export const hostOf = (address: string) => { try { return new URL(address).host } catch { return "" } }

/** A task still running when this device went offline may have moved on since; it reads unknown, not running. */
export const taskStale = (state: string, connected: boolean) => !connected && taskActive(state)

export function unreadCountLabel(count: number): string {
  return `${count} 条未读`
}

const queueMainTextCopy = {
  attachments: '连上并同步后才能发送附件。',
  newTask: '连上并同步后才能创建新任务。',
  otherTarget: '连上并同步后才能发给这个目标。',
} as const

/** First matching refusal for a queue-only send; null when plain `bot_main` text is allowed. */
export function queueMainTextRefusal(input: { hasFiles?: boolean; intent?: string; otherTarget?: boolean }): string | null {
  if (input.hasFiles) return queueMainTextCopy.attachments
  if (input.intent && input.intent !== 'continue') return queueMainTextCopy.newTask
  if (input.otherTarget) return queueMainTextCopy.otherTarget
  return null
}

/**
 * A work only the person can settle now reads as awaiting confirmation; a finished one as its outcome; a stop not yet
 * confirmed as that stop, which keeps being retried.
 */
export const shownState = (work: WorkCard, nodes: NodeInfo[] = []) =>
  confirmReason(work, nodes) ? "awaiting_confirmation" : work.outcome ?? work.stop ?? (work.state === "finished" ? "unknown" : work.state)
export const taskActive = (state: string) => ["accepted", "running", "interrupting", "dispatch_waiting", "stop_waiting", "stop_timed_out"].includes(state)
// Callers ask for every work of one snapshot in turn, so its children are grouped once per works array.
const childIndex = new WeakMap<readonly WorkCard[], ReadonlyMap<string, readonly WorkCard[]>>()
function childrenOf(works: readonly WorkCard[]) {
  let index = childIndex.get(works)
  if (!index) {
    const groups = new Map<string, WorkCard[]>()
    for (const work of works) {
      if (typeof work.parent !== "string") continue
      const group = groups.get(work.parent)
      if (group) group.push(work)
      else groups.set(work.parent, [work])
    }
    childIndex.set(works, index = groups)
  }
  return index
}
/**
 * A chat task's state: one that completed while a work it dispatched, or that work's own, still runs waits on them. No record
 * says so, so this reads only the works this device holds; a child not synced yet does not hold its parent.
 */
export function chatTaskState(work: WorkCard, works: readonly WorkCard[], nodes: NodeInfo[] = []): string {
  const state = shownState(work, nodes)
  if (state !== "completed") return state
  const seen = new Set([work.work_id]), children = childrenOf(works)
  const open = (id: string): boolean => (children.get(id) ?? []).some((child) => {
    if (seen.has(child.work_id)) return false
    seen.add(child.work_id)
    const shown = shownState(child, nodes)
    return taskActive(shown) || shown === "awaiting_confirmation" || open(child.work_id)
  })
  return open(work.work_id) ? "awaiting_children" : state
}

export type SummaryStep = { state: "done" | "current" | "pending"; text: string }

/** Only a summary made entirely of marked lines is a step list. It is the latest summary, not execution history. */
export function parseSummarySteps(summary: string): SummaryStep[] | null {
  if (!summary) return null
  const steps: SummaryStep[] = []
  for (const line of summary.split(/\r?\n/)) {
    const match = /^([✓→·]) +(.+)$/.exec(line)
    if (!match || !match[2].trim()) return null
    steps.push({ state: match[1] === "✓" ? "done" : match[1] === "→" ? "current" : "pending", text: match[2] })
  }
  return steps
}
