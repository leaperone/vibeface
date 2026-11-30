import assert from "node:assert/strict"
import test from "node:test"
import type { LiveProgress } from "../lib/progress.ts"
import { mergeProgress } from "../lib/progress.ts"
import type { ManagerJob } from "../workspace/types.ts"
import { presenceElapsed, replyDuration, replyPresence } from "./presence.ts"

const now = 1_000_000
type Job = Pick<ManagerJob, "state" | "hold_reason" | "runtime" | "message_id" | "trigger">
const job = (state: Job["state"], more: Partial<Job> = {}): Job => ({ state, trigger: "message:m1", message_id: "m1", ...more })
const runtime = (stage: NonNullable<Job["runtime"]>["stage"], attempted_at_ms = now - 2_000) => ({ provider: "codex", stage, attempted_at_ms }) as NonNullable<Job["runtime"]>
const live = (more: { tool?: string; at?: number } = {}): LiveProgress => ({ kind: "manager", key: "k", conversation_id: "c", trigger: "message:m1", source_node: "n", sequence: 1, text: "", items: [], needsRefresh: false, at: now - 1_000, ...more })
const presence = (input: Partial<Parameters<typeof replyPresence>[0]>) => replyPresence({ pending: [], jobs: [], progress: [], sentAt: (id) => id === "m1" ? now - 8_000 : undefined, reachable: true, now, ...input })
const pending = (delivery: "saved" | "uploading" | "submitting" | "accepted" | "unknown", rejected?: string) => ({ message_id: "m1", created_at_ms: now - 300, delivery, rejected })

test("a send shows at once, before the Node reports any job", () => {
  assert.deepEqual(presence({ pending: [pending("saved")] }), { phase: "sending", label: "正在发送", since: now - 300, active: true })
  assert.equal(presence({ pending: [pending("submitting")] })?.label, "正在发送")
  assert.equal(presence({ pending: [pending("accepted")] })?.label, "已送达，等待开始")
})

test("an uncertain or refused send claims nothing", () => {
  assert.equal(presence({ pending: [pending("unknown")] }), null)
  assert.equal(presence({ pending: [pending("saved", "refused")] }), null)
})

test("a sent message in the history bridges to its job, briefly and only while no job answered it", () => {
  const newestSent = { message_id: "m1", created_at_ms: now - 2_000 }
  assert.equal(presence({ newestSent })?.phase, "delivered")
  assert.equal(presence({ newestSent: { ...newestSent, created_at_ms: now - 20_000 } }), null)
  assert.equal(presence({ newestSent, jobs: [job("failed")] }), null)
})

test("a waiting job names its queue hold", () => {
  assert.deepEqual(presence({ jobs: [job("queued", { hold_reason: "provider_serial" })] }), { phase: "held", label: "等待 AI 空闲", since: now - 8_000, active: false })
  assert.equal(presence({ jobs: [job("pending_delivery")] })?.label, "排队中")
})

test("a starting turn names the provider stage until progress arrives", () => {
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("launch") })] })?.label, "正在启动 AI 程序")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("run") })] })?.label, "思考中")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("launch") })], progress: [live()] })?.label, "思考中")
})

test("a running tool is named, and an unknown one stays generic", () => {
  assert.deepEqual(presence({ jobs: [job("running")], progress: [live({ tool: "command" })] }), { phase: "tool", label: "正在运行命令", since: now - 8_000, active: true })
  assert.equal(presence({ jobs: [job("running")], progress: [live({ tool: "tool" })] })?.label, "正在使用工具")
})

test("a silent turn says it waits on the provider, unless a tool is running", () => {
  const silent = [live({ at: now - 61_000 })]
  assert.deepEqual(presence({ jobs: [job("running", { runtime: runtime("run", now - 90_000) })], progress: silent }), { phase: "stalled", label: "还在等 Codex 响应", since: now - 8_000, active: false })
  assert.equal(presence({ jobs: [job("running")], progress: [live({ at: now - 61_000, tool: "command" })] })?.phase, "tool")
})

test("stopping and an unreachable device outrank the rest", () => {
  assert.equal(presence({ jobs: [job("cancelling")], progress: [live({ tool: "command" })] })?.label, "正在停止")
  assert.equal(presence({ jobs: [job("running")], reachable: false })?.label, "暂时收不到进展")
})

test("the running reply is described, not a message queued behind it", () => {
  assert.equal(presence({ jobs: [job("queued", { trigger: "message:m2", message_id: "m2", hold_reason: "active_turn" }), job("running")] })?.label, "思考中")
})

test("tool events set and clear the running tool without disturbing the status other screens read", () => {
  const event = (sequence: number, progress: object) => ({ type: "manager_progress" as const, conversation_id: "c", trigger: "message:m1", source_node: "n", sequence, progress }) as Parameters<typeof mergeProgress>[1]
  let items = mergeProgress([], event(1, { type: "tool", name: "command", status: "running" }), 5)
  assert.equal(items[0].tool, "command")
  assert.equal(items[0].status, "running")
  assert.equal(items[0].at, 5)
  items = mergeProgress(items, event(2, { type: "text_delta", text: "hi" }), 6)
  assert.equal(items[0].tool, "command")
  items = mergeProgress(items, event(3, { type: "tool", name: "command", status: "completed" }), 7)
  assert.equal(items[0].tool, undefined)
  assert.equal(items[0].at, 7)
})

test("the clock appears only after a real wait", () => {
  assert.equal(presenceElapsed({ since: now - 3_000 }, now), null)
  assert.equal(presenceElapsed({ since: now - 12_000 }, now), "12 秒")
  assert.equal(presenceElapsed({ since: null }, now), null)
  assert.equal(replyDuration(now - 41_000, now), "41 秒")
  assert.equal(replyDuration(now - 2_000, now), null)
  assert.equal(replyDuration(undefined, now), null)
})
