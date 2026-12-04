import assert from "node:assert/strict"
import test from "node:test"
import type { LiveProgress } from "../lib/progress.ts"
import { mergeProgress } from "../lib/progress.ts"
import type { ManagerJob, NodeInfo, WorkCard } from "../workspace/types.ts"
import { activeHandoffs, announced, besideStream, emptyHandoffs, handoffsEqual, pendingOnTheWay, presenceElapsed, presenceMood, presenceOwnRow, presenceTicks, replyConnection, replyDuration, replyPresence } from "./presence.ts"

const now = 1_000_000
type Job = Pick<ManagerJob, "state" | "hold_reason" | "runtime" | "message_id" | "reply_message_id" | "trigger">
const job = (state: Job["state"], more: Partial<Job> = {}): Job => ({ state, trigger: "message:m1", message_id: "m1", ...more })
const runtime = (stage: NonNullable<Job["runtime"]>["stage"], attempted_at_ms = now - 2_000) => ({ provider: "codex", stage, attempted_at_ms }) as NonNullable<Job["runtime"]>
const live = (more: { tools?: string[]; at?: number; status?: string; conversation_id?: string } = {}): LiveProgress => ({
  kind: "manager", key: "k", conversation_id: more.conversation_id ?? "c", trigger: "message:m1", source_node: "n", sequence: 1, text: "", items: [], needsRefresh: false,
  at: more.at ?? now - 1_000, status: more.status, tools: (more.tools ?? []).map((name, index) => ({ item_id: `t${index}`, name })),
})
const history: Record<string, number> = { m1: now - 8_000 }
const presence = (input: Partial<Parameters<typeof replyPresence>[0]>) => replyPresence({ conversationId: "c", pending: [], jobs: [], progress: [], sentAt: (id) => history[id], connection: "online", now, ...input })
const pending = (delivery: "saved" | "uploading" | "submitting" | "accepted" | "unknown", more: { rejected?: string; stage?: "refused" | "unknown" | "owner_accepted" | "entry_accepted" } = {}) =>
  ({ message_id: "m9", created_at_ms: now - 300, delivery, rejected: more.rejected, receipt: more.stage ? { stage: more.stage } as NonNullable<Parameters<typeof replyPresence>[0]["pending"][number]["receipt"]> : undefined })

test("a send shows at once, before the Node reports any job", () => {
  assert.deepEqual(presence({ pending: [pending("saved")] }), { phase: "sending", label: "正在确认送达", since: now - 300, active: true })
  assert.equal(presence({ pending: [pending("submitting")] })?.label, "正在确认送达")
  assert.equal(presence({ pending: [pending("accepted", { stage: "owner_accepted" })] })?.label, "已送达，等待处理")
  assert.deepEqual(presence({ pending: [pending("accepted", { stage: "entry_accepted" })] }), { phase: "forwarding", label: "已收到，正转给负责设备", since: now - 300, active: true })
  assert.equal(presence({ pending: [{ ...pending("accepted", { stage: "entry_accepted" }), created_at_ms: now - 15_000 }] })?.hint, "设备响应稍慢，不用重发")
  assert.deepEqual(presence({ pending: [pending("saved")], connection: "offline" }), { phase: "sending", label: "本机已断线，重连后发送", since: null, active: false })
  assert.equal(presence({ pending: [pending("accepted", { stage: "owner_accepted" })], connection: "offline" })?.label, "本机已断线，重连后继续显示", "a message already handed over is not sent again")
  assert.equal(presence({ pending: [pending("uploading")], connection: "offline" })?.label, "本机已断线，重连后发送")
  assert.equal(presence({ pending: [pending("submitting")], connection: "offline" })?.label, "本机已断线，重连后继续显示")
})

test("an uncertain or refused send claims nothing", () => {
  assert.equal(presence({ pending: [pending("unknown")] }), null)
  assert.equal(presence({ pending: [pending("saved", { rejected: "refused" })] }), null)
  assert.equal(presence({ pending: [pending("accepted", { stage: "refused" })] }), null, "a refusal arrives as an accepted delivery with a refused receipt")
  assert.equal(presence({ pending: [pending("accepted", { stage: "unknown" })] }), null)
})

test("a sent message in the history bridges to its job, briefly and only while no job answered it", () => {
  const newestSent = { message_id: "m1", created_at_ms: now - 2_000 }
  assert.equal(presence({ newestSent })?.phase, "delivered")
  assert.equal(presence({ newestSent: { ...newestSent, created_at_ms: now - 15_000 } })?.hint, "设备响应稍慢，不用重发")
  assert.equal(presence({ newestSent: { ...newestSent, created_at_ms: now - 35_000 } }), null)
  assert.equal(presence({ newestSent: { ...newestSent, created_at_ms: now + 90_000 } }), null, "another device's fast clock does not stretch the wait")
  assert.equal(presence({ newestSent, jobs: [job("failed")] }), null)
})

test("a waiting job names its queue hold in the chat's words", () => {
  assert.deepEqual(presence({ jobs: [job("queued", { hold_reason: "provider_serial" })] }), { phase: "held", label: "等待 AI 空闲", since: now - 8_000, active: false })
  assert.equal(presence({ jobs: [job("queued", { hold_reason: "active_turn" })] })?.label, "等上一条回复完成")
  assert.equal(presence({ jobs: [job("pending_delivery")] })?.label, "排队中")
})

test("a starting turn names its provider until progress arrives", () => {
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("launch") })] })?.label, "正在启动 Codex")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("authentication") })] })?.label, "正在启动 Codex")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("compact") })] })?.label, "正在整理上下文")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("handoff") })] })?.label, "正在交接上下文")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("read_back") })] })?.label, "正在确认进展")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("record") })] })?.label, "正在整理回复")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("run") })] })?.label, "思考中")
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("launch") })], progress: [live()] })?.label, "思考中")
})

test("a running tool is named, and an unknown one stays generic", () => {
  assert.deepEqual(presence({ jobs: [job("running")], progress: [live({ tools: ["command"] })] }), { phase: "tool", label: "正在运行命令", since: now - 8_000, active: true })
  assert.equal(presence({ jobs: [job("running")], progress: [live({ tools: ["tool"] })] })?.label, "正在使用工具")
  assert.equal(presence({ jobs: [job("running")], progress: [live({ tools: ["command"], conversation_id: "other" })] })?.label, "思考中", "another conversation's progress is not this one's")
})

test("quiet is said only from what this device itself heard", () => {
  assert.deepEqual(presence({ jobs: [job("running", { runtime: runtime("run", now - 90_000) })], progress: [live({ at: now - 61_000 })] }), { phase: "quiet", label: "仍在处理，暂未收到新进展", hint: "可先离开，或查看动态", since: now - 8_000, active: false })
  assert.equal(presence({ jobs: [job("running", { runtime: runtime("run", now - 600_000) })] })?.phase, "thinking", "a reload that lost its progress, or another device's clock, proves no silence")
  assert.equal(presence({ jobs: [job("running")], progress: [live({ at: now - 61_000, tools: ["command"] })] })?.phase, "tool")
})

test("long active waits show calm background reassurance and work recap bridges handoff completion", () => {
  const longHistory: Record<string, number> = { m2: now - 25_000 }
  const longTurn = presence({ jobs: [job("running", { trigger: "message:m2", message_id: "m2" })], sentAt: (id) => longHistory[id] })
  assert.equal(longTurn?.phase, "thinking")
  assert.equal(longTurn?.hint, "后台处理中，可先离开，完成后会提醒")

  const doneWork = { work_id: "w1", state: "finished" as const, outcome: "completed" as const, dispatched_at_ms: now - 40_000, finished_at_ms: now - 4_000 }
  const recapJob = presence({ jobs: [job("running", { trigger: "work:w1", message_id: undefined })], works: [doneWork] })
  assert.deepEqual(recapJob, { phase: "summarizing", label: "任务已完成，正在整理回复", since: now - 4_000, active: true })
  const failedWork = { ...doneWork, work_id: "w2", outcome: "failed" as const }
  assert.equal(presence({ jobs: [job("running", { trigger: "work:w2", message_id: undefined })], works: [failedWork] })?.label, "任务失败，正在整理回复")
  assert.equal(presence({ works: [failedWork], latestAssistantAt: now - 50_000 })?.label, "任务失败，正在整理回复")
  const stoppedWork = { ...doneWork, work_id: "w3", outcome: "interrupted" as const }
  assert.equal(presence({ jobs: [job("running", { trigger: "work:w3", message_id: undefined })], works: [stoppedWork] })?.label, "任务已中断，正在整理回复")
  assert.equal(presence({ works: [stoppedWork], latestAssistantAt: now - 50_000 })?.label, "任务已中断，正在整理回复")
  assert.equal(presence({ jobs: [job("running", { trigger: "work:missing", message_id: undefined })], works: [] })?.label, "任务已结束，正在整理回复")
  const bridged = presence({ works: [doneWork], latestAssistantAt: now - 50_000 })
  assert.deepEqual(bridged, { phase: "summarizing", label: "任务已完成，正在整理回复", since: now - 4_000, active: true })
  const skewedWork = { ...doneWork, finished_at_ms: now + 2_000 }
  assert.equal(presence({ works: [skewedWork], latestAssistantAt: now - 50_000 })?.phase, "summarizing", "mild remote clock lead still bridges to recap")
  assert.equal(presence({ works: [{ ...doneWork, trigger: "task:root" }], latestAssistantAt: now - 50_000 }), null, "task-scoped sub-works do not bridge into main chat")
  assert.equal(presence({ works: [{ ...doneWork, trigger: "assignment:a1" }], latestAssistantAt: now - 50_000 }), null, "assignment sub-works do not bridge into main chat")
  assert.equal(presence({ works: [{ ...doneWork, target: { kind: "task", task_id: "t1" } }], latestAssistantAt: now - 50_000 }), null, "non-main work targets do not bridge into main chat")
  assert.equal(presence({ works: [doneWork], latestAssistantAt: now - 1_000 }), null, "an assistant message after finish already reported the work")
  assert.equal(presence({ works: [{ ...doneWork, finished_at_ms: now - 20_000 }], latestAssistantAt: now - 50_000 }), null, "recap bridge expires quickly")
  assert.equal(presence({ jobs: [job("running", { trigger: "work_question:q1", message_id: undefined })] })?.label, "正在处理任务提问")
})

test("activeHandoffs builds read-only inline rows with live steps and calm reassurance", () => {
  const work = (more: Partial<WorkCard> = {}): WorkCard => ({
    work_id: "w1", target_node: "node-b", cwd: "/repo", title: "排查登录问题", state: "running", summary: "", outcome: null,
    failure_reason: null, dispatcher: "node-a", call_ref: "c1", continues: null, parent: null, thread: null, phase: "running",
    dispatched_at_ms: now - 25_000, finished_at_ms: null, ...more,
  })
  const nodes: NodeInfo[] = [{ device_id: "node-b", name: "Mac Studio", online: true, revoked: false } as NodeInfo]
  const nativeLive: LiveProgress = {
    kind: "native", key: "n1", conversation_id: "c", work_id: "w1", target_node: "node-b", sequence: 2, text: "", items: [],
    needsRefresh: false, at: now - 1_000, tools: [{ item_id: "t1", name: "file change" }],
  }
  const active = activeHandoffs({ works: [work()], nodes, progress: [nativeLive], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(active.items.length, 1)
  assert.deepEqual(active.items[0], { work_id: "w1", title: "排查登录问题", device: "Mac Studio", state: "running", step: "正在修改文件", active: true, away: false, stale: false, since: now - 25_000 })
  assert.equal(active.reassurance, "后台处理中，可先离开，完成后会提醒")
  assert.equal(active.needsClock, false)

  const asking = activeHandoffs({ works: [work()], nodes, progress: [], online: true, askingWorkIds: new Set(["w1"]), deviceName: () => "Mac Studio", now })
  assert.equal(asking.items.length, 0, "a work already asking in a QuestionCard stays out of the handoff strip")

  const stepWork = work({ work_id: "w2", summary: "✓ 读取日志\n→ 修改登录校验\n· 运行测试", dispatched_at_ms: now - 6_000 })
  const withSteps = activeHandoffs({ works: [stepWork], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(withSteps.items[0].step, "修改登录校验")
  assert.equal(withSteps.reassurance, null)
  assert.equal(withSteps.needsClock, true)

  const pendingOnlySteps = work({ work_id: "w3", summary: "✓ 读取日志\n· 运行测试", dispatched_at_ms: now - 6_000 })
  assert.equal(activeHandoffs({ works: [pendingOnlySteps], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now }).items[0].step, "运行测试")
  const allDoneSteps = work({ work_id: "w4", summary: "✓ 读取日志\n✓ 运行测试", phase: "finishing", dispatched_at_ms: now - 6_000 })
  assert.equal(activeHandoffs({ works: [allDoneSteps], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now }).items[0].step, "正在收尾")

  const dispatching = activeHandoffs({ works: [work({ state: "dispatch_waiting" }), work({ work_id: "w5", state: "accepted" })], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(dispatching.items[0].step, "已接收，准备开始")
  assert.equal(dispatching.items[1].step, "正在转交设备")

  const stopping = activeHandoffs({ works: [work({ state: "interrupting", dispatched_at_ms: now - 30_000 })], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(stopping.items[0].active, false)
  assert.equal(stopping.items[0].step, "正在停止")
  assert.equal(stopping.reassurance, null)

  const awayNodes: NodeInfo[] = [{ device_id: "node-b", name: "Mac Studio", online: false, revoked: false } as NodeInfo]
  const away = activeHandoffs({ works: [work({ state: "dispatch_waiting" })], nodes: awayNodes, progress: [], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(away.items[0].away, true)
  assert.equal(away.items[0].active, false)
  assert.equal(away.reassurance, "设备上线后会自动继续，不用重发")

  const offline = activeHandoffs({ works: [work()], nodes, progress: [], online: false, deviceName: () => "Mac Studio", now })
  assert.equal(offline.items[0].stale, true)
  assert.equal(offline.reassurance, null, "offline strip does not stack a third offline banner")
  assert.equal(handoffsEqual(active, activeHandoffs({ works: [work()], nodes, progress: [nativeLive], online: true, deviceName: () => "Mac Studio", now })), true)
  const none = activeHandoffs({ works: [], nodes, progress: [], online: true, deviceName: () => "Mac Studio", now })
  assert.equal(none, emptyHandoffs)
  assert.deepEqual(emptyHandoffs, { items: [], reassurance: null, needsClock: false })
})

test("stopping and a lost connection outrank the rest, each saying which side is gone", () => {
  assert.equal(presence({ jobs: [job("cancelling")], progress: [live({ tools: ["command"] })] })?.label, "正在停止")
  assert.equal(presence({ jobs: [job("running")], connection: "offline" })?.label, "本机已断线，重连后继续显示")
  assert.equal(presence({ jobs: [job("running")], connection: "unreachable" })?.label, "Bot 所在设备暂时连不上")
})

test("the turn holding the reply is described, not a message queued behind it or steered into it", () => {
  assert.equal(presence({ jobs: [job("queued", { trigger: "message:m2", message_id: "m2", hold_reason: "active_turn" }), job("running")] })?.label, "思考中")
  const steered = presence({ jobs: [job("steering", { trigger: "message:m2", message_id: "m2" }), job("running")], progress: [live({ tools: ["command"] })] })
  assert.equal(steered?.label, "正在运行命令")
  assert.equal(steered?.since, now - 8_000)
})

test("a reply this device already shows ends the row, and one produced elsewhere keeps it until it lands", () => {
  history.r1 = now - 100
  try {
    assert.equal(presence({ jobs: [job("running", { reply_message_id: "r1" })], progress: [live({ tools: ["command"] })] }), null, "the snapshot may still say running after the reply arrived")
    assert.equal(presence({ jobs: [job("completed", { reply_message_id: "r1" })] }), null)
  } finally { delete history.r1 }
  assert.deepEqual(presence({ jobs: [job("completed", { reply_message_id: "r1" })] }), { phase: "landing", label: "正在取回回复", since: null, active: true })
})

test("tools are tracked one by one, whatever a provider calls running, and a gap forgets them", () => {
  const event = (sequence: number, progress: object) => ({ type: "manager_progress" as const, conversation_id: "c", trigger: "message:m1", source_node: "n", sequence, progress }) as Parameters<typeof mergeProgress>[1]
  const names = (items: LiveProgress[]) => items[0].tools.map((tool) => tool.name)
  let items = mergeProgress([], event(1, { type: "tool", item_id: "a", name: "command", status: "running" }), 5)
  items = mergeProgress(items, event(2, { type: "tool", item_id: "b", name: "web search", status: "in_progress" }), 6)
  assert.deepEqual(names(items), ["command", "web search"])
  assert.equal(items[0].status, "in_progress", "the status other screens read is untouched")
  items = mergeProgress(items, event(3, { type: "text_delta", text: "hi" }), 7)
  items = mergeProgress(items, event(4, { type: "tool", item_id: "a", name: "command", status: "completed" }), 8)
  assert.deepEqual(names(items), ["web search"], "one tool ending leaves the other running")
  assert.equal(items[0].at, 8)
  items = mergeProgress(items, event(6, { type: "text_delta", text: "!" }), 9)
  assert.deepEqual(names(items), [], "the missed event may have been the ending")
  assert.equal(items[0].needsRefresh, true)
  items = mergeProgress(items, event(7, { type: "tool", item_id: "c", name: "file change", status: "running" }), 10)
  assert.deepEqual(names(items), ["file change"], "a tool reported after the gap counts again")
  assert.deepEqual(names(mergeProgress([], event(40, { type: "tool", item_id: "d", name: "command", status: "running" }), 11)), ["command"], "joining a turn midway still shows its tool")
})

test("the face thinks only while a turn works and sleeps while cut off", () => {
  const mood = (phase: Parameters<typeof presenceMood>[0]["phase"], active = true) => presenceMood({ phase, active })
  assert.equal(mood("thinking"), "thinking")
  assert.equal(mood("tool"), "thinking")
  assert.equal(mood("held", false), "idle")
  assert.equal(mood("sending"), "idle")
  assert.equal(mood("sending", false), "asleep", "a send held back by a lost connection")
  assert.equal(mood("quiet", false), "idle")
  assert.equal(mood("unreachable", false), "asleep")
  assert.equal(besideStream("tool"), true)
  assert.equal(besideStream("thinking"), false)
  assert.equal(besideStream("held"), false)
  assert.equal(announced("tool"), false)
  assert.equal(announced("offline"), true)
})

test("the clock is watched only when it alone can change the row", () => {
  const ticks = (input: Partial<Parameters<typeof presenceTicks>[0]>) => presenceTicks({ conversationId: "c", jobs: [], progress: [], now, ...input })
  assert.equal(ticks({ jobs: [job("queued", { hold_reason: "provider_serial" })] }), false, "a long hold changes by an event, not by time")
  assert.equal(ticks({ jobs: [job("running")] }), false, "a turn not heard from cannot go quiet")
  assert.equal(ticks({ jobs: [job("running")], progress: [live()] }), true)
  assert.equal(ticks({ jobs: [job("running")], progress: [live({ at: now - 70_000 })] }), false, "once quiet is reached, the 5s timer stops")
  assert.equal(ticks({ newestSent: { message_id: "m1", created_at_ms: now - 2_000 } }), true)
  assert.equal(ticks({ newestSent: { message_id: "m1", created_at_ms: now - 60_000 } }), false)
  assert.equal(ticks({ newestSent: { message_id: "m1", created_at_ms: now - 2_000 }, jobs: [job("completed")] }), false)
  assert.equal(ticks({ jobs: [job("running", { trigger: "work:w1", message_id: undefined })], works: [{ work_id: "w1", state: "finished", outcome: "completed", dispatched_at_ms: now - 40_000, finished_at_ms: now - 4_000 }] }), true)
})

test("this device's connection is recorded as the presence row sees it", () => {
  assert.equal(replyConnection(false, true), "offline")
  assert.equal(replyConnection(true, false), "unreachable")
  assert.equal(replyConnection(true, true), "online")
  assert.equal(replyConnection(true, undefined), "online")
})

test("a send already in history is not still on the way", () => {
  assert.equal(pendingOnTheWay([pending("saved")], []).length, 1)
  assert.equal(pendingOnTheWay([pending("saved")], [{ message_id: "m9" }]).length, 0)
  assert.equal(pendingOnTheWay([pending("unknown")], []).length, 0)
})

test("a new send's wait gets its own row while an older reply still streams", () => {
  assert.equal(presenceOwnRow({ phase: "thinking", label: "思考中", since: null, active: true }, false), true)
  assert.equal(presenceOwnRow({ phase: "thinking", label: "思考中", since: null, active: true }, true), false)
  assert.equal(presenceOwnRow({ phase: "sending", label: "正在确认送达", since: null, active: true }, true), true)
  assert.equal(presenceOwnRow({ phase: "forwarding", label: "已收到，正转给负责设备", since: null, active: true }, true), true)
  assert.equal(presenceOwnRow({ phase: "delivered", label: "已送达，等待处理", since: null, active: true }, true), true)
  assert.equal(presenceOwnRow({ phase: "held", label: "排队中", since: null, active: false }, true), true)
  assert.equal(presenceOwnRow(null, false), false)
})

test("the clock appears only after a real wait and never counts below zero", () => {
  assert.equal(presenceElapsed({ since: now - 3_000 }, now), null)
  assert.equal(presenceElapsed({ since: now - 12_000 }, now), "12 秒")
  assert.equal(presenceElapsed({ since: now + 30_000 }, now), null)
  assert.equal(presenceElapsed({ since: null }, now), null)
  assert.equal(replyDuration(now - 41_000, now), "41 秒")
  assert.equal(replyDuration(now - 2_000, now), null)
  assert.equal(replyDuration(undefined, now), null)
})
