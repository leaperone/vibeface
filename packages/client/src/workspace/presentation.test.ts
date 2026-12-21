import assert from "node:assert/strict"
import test from "node:test"
import { assertDeferredInputControllable, buildTaskDag, channelBotCountLine, channelCoordinatorRoster, contextSourceSummary, deferredInputAlreadySubmitted, deferredInputControllable, inputDeliveryDescriptor, inputReceiptDescriptor, inputReceiptLocksDeferredControl, pendingInputLabel, steeringSupplementReceiptLine, taskDagDefaultTitle, taskDagDependencyLine, taskDagNodeSubtitle, taskDagProgressSummary, workspaceTaskStateDescriptor } from "./presentation.ts"
import type { PendingMessage } from "../chat/types.ts"
import type { InputReceipt, WorkspaceAssignment, WorkspaceTask } from "./types.ts"

test("workspace task descriptors cover every state", () => {
  const states = Object.keys(workspaceTaskStateDescriptor) as WorkspaceTask["state"][]
  assert.equal(states.length, 10)
  assert.equal(workspaceTaskStateDescriptor.needs_reconciliation.attention, true)
  assert.equal(workspaceTaskStateDescriptor.running.active, true)
  assert.deepEqual(workspaceTaskStateDescriptor.completed.allowedActions, [])
})

test("input delivery and receipt descriptors are exhaustive, including unknown outcomes", () => {
  const deliveries = ["saved", "uploading", "submitting", "accepted", "unknown"] as PendingMessage["delivery"][]
  const receipts = ["entry_accepted", "owner_accepted", "submitting", "provider_accepted", "associated", "refused", "unknown"] as InputReceipt["stage"][]
  assert.deepEqual(deliveries.map((stage) => inputDeliveryDescriptor[stage].label), ["本地已保存", "本地已保存，附件准备中", "正在发送给连接的设备", "连接的设备已接收", "是否送达尚未确认"])
  assert.equal(inputDeliveryDescriptor.unknown.attention, true)
  assert.equal(inputReceiptDescriptor.unknown.attention, true)
  assert.equal(inputReceiptDescriptor.submitting.active, true)
  assert.equal(receipts.length, Object.keys(inputReceiptDescriptor).length)
})


test("deferred input control only allows accepted or refused receipts", () => {
  assert.equal(deferredInputControllable("entry_accepted"), true)
  assert.equal(deferredInputControllable("owner_accepted"), true)
  assert.equal(deferredInputControllable("refused"), true)
  assert.equal(deferredInputControllable("submitting"), false)
  assert.equal(deferredInputControllable("unknown"), false)
  assert.doesNotThrow(() => assertDeferredInputControllable({ stage: "entry_accepted" }))
  assert.throws(() => assertDeferredInputControllable({ code: "input_not_saved" }), { message: deferredInputAlreadySubmitted })
  assert.throws(() => assertDeferredInputControllable({ stage: "submitting" }), { message: deferredInputAlreadySubmitted })
  assert.equal(inputReceiptLocksDeferredControl("submitting"), true)
  assert.equal(inputReceiptLocksDeferredControl("provider_accepted"), true)
  assert.equal(inputReceiptLocksDeferredControl("associated"), true)
  assert.equal(inputReceiptLocksDeferredControl("unknown"), true)
  assert.equal(inputReceiptLocksDeferredControl("entry_accepted"), false)
  assert.equal(inputReceiptLocksDeferredControl(undefined), false)
  assert.equal(steeringSupplementReceiptLine({ id: "msg" }), "补充 msg · 执行服务已接受输入 · 回合归属尚未确认")
  assert.equal(steeringSupplementReceiptLine({ id: "msg", actualTurnId: "turn-1" }), "补充 msg · 执行服务已接受输入 · 实际回合 turn-1")
})

test("the input label keeps an unknown delivery distinct from a final refusal", () => {
  const receipt: InputReceipt = {
    message_id: "input", target: { kind: "bot_main", bot_id: "bot" }, stage: "refused",
    actual_turn_id: null, reason: null, retry_safe: true, control_event: null,
  }
  assert.equal(pendingInputLabel({ delivery: "unknown", receipt }), "重试请求待确认")
  assert.equal(pendingInputLabel({ delivery: "accepted", receipt }), "已拒绝")
  assert.equal(pendingInputLabel({ delivery: "unknown", receipt, rejected: "对话已改变" }), "已拒绝 · 对话已改变")
  assert.equal(pendingInputLabel({ delivery: "unknown", receipt, rejected: "对话已改变", rejection_code: "input_missing" }), "这条输入的送达结果仍未确认")
})

test("context source counts follow the shared label order and omit empty kinds", () => {
  assert.deepEqual(contextSourceSummary([
    { kind: "attachment" }, { kind: "trigger" }, { kind: "attachment" },
  ]), [
    { kind: "trigger", label: "本轮交代", count: 1 },
    { kind: "attachment", label: "附件", count: 2 },
  ])
})

test("buildTaskDag builds hierarchy, dependency titles, and progress counts", () => {
  const base = {
    request: "req", expected_result: "res", source_events: [], reply_only: false, revision: 1,
    action: "continue" as const, request_event: "ev", event_hash: "ev",
  }
  const tasks: WorkspaceTask[] = [
    { ...base, task_id: "root", root_task_id: "root", owner_bot: "coord", title: "总目标", dependencies: ["c2"], created_at_ms: 1, updated_at_ms: 3, state: "waiting_dependencies", waiting_reason: "等前置任务完成" },
    { ...base, task_id: "c1", root_task_id: "root", parent_task_id: "root", owner_bot: "backend", title: "后端接口", dependencies: [], created_at_ms: 2, updated_at_ms: 2, state: "completed", current_assignment: "a1" },
    { ...base, task_id: "c2", root_task_id: "root", parent_task_id: "root", owner_bot: "frontend", title: "前端页面", dependencies: ["c1"], created_at_ms: 3, updated_at_ms: 3, state: "running", provider: "antigravity" },
  ]
  const assignments: WorkspaceAssignment[] = [
    {
      assignment_id: "a1", task_id: "c1", started_revision: 1, bot_id: "backend", execution_node: "node-1",
      bot_owner_epoch: 1, basis: {}, resource_roots: [], automatic: true, state: "completed", event_hash: "ev1", created_at_ms: 2,
    },
  ]
  const dag = buildTaskDag(tasks, assignments, "root")
  assert.equal(dag.total, 3)
  assert.equal(dag.completed, 1)
  assert.equal(dag.running, 1)
  assert.equal(dag.waitingDependencies, 1)
  assert.equal(dag.percent, 33)
  assert.equal(dag.roots.length, 1)
  assert.equal(dag.roots[0]?.children.length, 2)
  assert.deepEqual(dag.roots[0]?.children[1]?.dependencyTitles, ["后端接口"])
  assert.equal(dag.roots[0]?.children[0]?.assignment?.execution_node, "node-1")
  assert.equal(taskDagDefaultTitle, "任务协作进度")
  assert.equal(taskDagProgressSummary(dag), "已完成 1/3 · 执行中 1 · 等待依赖 1")
  assert.equal(taskDagProgressSummary({ completed: 2, total: 2, running: 0, waitingDependencies: 0, waitingUser: 1 }), "已完成 2/2 · 待确认 1")
  assert.equal(taskDagNodeSubtitle({}), "所属 Bot 未加载")
  assert.equal(taskDagNodeSubtitle({ botName: "后端", deviceName: "Mac", provider: "antigravity" }), "后端 · Mac · Antigravity")
  assert.equal(taskDagDependencyLine(["后端接口", "数据库"]), "依赖：后端接口、数据库")
  assert.notEqual(taskDagDependencyLine(["后端接口"]), workspaceTaskStateDescriptor.waiting_dependencies.label)
  const bots = [{ bot_id: "coord", name: "协调" }, { bot_id: "backend", name: "后端" }]
  assert.equal(channelCoordinatorRoster(["backend", "coord"], "coord", bots), "后端、协调 · 默认协调 协调")
  assert.equal(channelBotCountLine(2, "missing", bots), "2 个 Bot · 默认协调 Bot 未加载")
})
