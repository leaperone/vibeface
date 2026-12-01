import assert from "node:assert/strict"
import test from "node:test"
import type { DispatchState, ManagerJob, WorkRecord, WorkState } from "../workspace/types.ts"
import { requestRuns } from "./runs.ts"
import type { TranscriptMessage } from "./types.ts"

const message = (message_id: string, extra: Partial<TranscriptMessage> = {}): TranscriptMessage => ({ message_id, role: "user", text: `ask ${message_id}`, event_hash: `h-${message_id}`, created_at_ms: 1, ...extra })
const reply = (message_id: string, in_reply_to: string) => message(message_id, { role: "assistant", in_reply_to })
type Taken = Extract<WorkRecord, { state: WorkState }>
const fields = (work_id: string, trigger: string) => ({ work_id, trigger, target_node: "mac", cwd: "/project", title: work_id, prompt: "", summary: "", result_text: "", failure_reason: null })
const work = (work_id: string, trigger: string, extra: Partial<Taken> = {}): WorkRecord => ({
  ...fields(work_id, trigger), outcome: "completed",
  dispatcher: "bot", call_ref: `call-${work_id}`, continues: null, parent: null, thread: null, phase: null, dispatched_at_ms: 1, finished_at_ms: 2,
  state: "finished", resolved: { provider: "codex", model: null }, ...extra,
})
const running = (work_id: string, trigger: string, extra: Partial<Taken> = {}) => work(work_id, trigger, { state: "running", outcome: null, finished_at_ms: null, ...extra })
const dispatch = (work_id: string, trigger: string, state: DispatchState): WorkRecord => ({ ...fields(work_id, trigger), outcome: null, state })
const question = (question_id: string, session_id: string, node = "mac") => ({ question_id, about: { node, agent: "codex" as const, session_id, cwd: "/project", summary: "" } })
const job = (trigger: string, state: ManagerJob["state"]): ManagerJob => ({ trigger, state, scope: { kind: "main" } })
const shape = (result: ReturnType<typeof requestRuns<WorkRecord, { message_id: string; trigger?: string }, ReturnType<typeof question>>>) => ({
  runs: result.runs.map((run) => [run.message_id, run.works.map((item) => item.work_id), run.sent.map((item) => item.message_id), run.questions.map((item) => item.question_id)]),
  loose: [result.loose.works.map((item) => item.work_id), result.loose.sent.map((item) => item.message_id), result.loose.questions.map((item) => item.question_id)],
})
const none = { messages: [], works: [], sent: [], questions: [], jobs: [] }

test("works sit under the request that started them, newest request first", () => {
  const messages = [message("m1", { text: "  重做登录页\n并发到测试环境 " }), reply("r1", "m1"), message("m2", { text: "", attachments: [{ hash: "a", size: 1, name: "日志.txt" }, { hash: "b", size: 1, name: "截图.png" }] })]
  const result = requestRuns({ ...none, messages, works: [work("a", "message:m1"), work("b", "message:m2"), work("c", "message:m1")] })
  assert.deepEqual(shape(result), { runs: [["m2", ["b"], [], []], ["m1", ["a", "c"], [], []]], loose: [[], [], []] }, "by the chat's order, not by clocks; a run keeps its works in the order given")
  assert.equal(result.runs[1].text, "重做登录页\n并发到测试环境")
  assert.equal(result.runs[0].text, "日志.txt、截图.png", "a request of files alone reads as their names")
  assert.equal(result.runs[0].created_at_ms, 1)
})

test("a follow-up work leads back through the works before it to the person's message", () => {
  const messages = [message("m1"), reply("r1", "m1")]
  const works = [work("root", "message:m1"), work("after-result", "work:root"), work("by-task", "task:after-result"), work("deep", "work:by-task")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works })), { runs: [["m1", ["root", "after-result", "by-task", "deep"], [], []]], loose: [[], [], []] })
  const broken = [work("a", "work:b"), work("b", "task:a"), work("lost", "work:gone"), work("ok", "message:m1")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: broken })), { runs: [["m1", ["ok"], [], []]], loose: [["a", "b", "lost"], [], []] }, "a cycle or a missing work ends nowhere")
})

test("what no recorded field ties to a request of the person stays loose", () => {
  const messages = [message("m1"), reply("r1", "m1"), message("from-bot", { role: "bot" }), reply("routine", "schedule:daily:100")]
  const works = [work("ok", "message:m1"), work("unloaded", "message:older"), work("by-reply", "message:r1"), work("by-bot", "bot_message:from-bot"), work("by-schedule", "schedule:daily:100"), work("after-schedule", "work:by-schedule"), work("untagged", "")]
  const sent = [{ message_id: "s1" }, { message_id: "s2", trigger: "work:ok" }, { message_id: "s3", trigger: "bot_message:from-bot" }]
  const questions = [question("settings", "provider-setup-1"), question("other-device", "t-ok", "mini")]
  assert.deepEqual(shape(requestRuns({ messages, works: [...works, running("on", "message:m1", { thread_id: "t-ok" })], sent, questions, jobs: [] })), {
    runs: [["m1", ["ok", "on"], ["s2"], []]],
    loose: [["unloaded", "by-reply", "by-bot", "by-schedule", "after-schedule", "untagged"], ["s1", "s3"], ["settings", "other-device"]],
  }, "a sent message joins a run only through a trigger; a question only through its work's device and session")
  assert.deepEqual(requestRuns(none), { runs: [], loose: { works: [], sent: [], questions: [] } })
})

test("a question belongs to the request of the work whose session asked it", () => {
  const messages = [message("m1"), message("m2")]
  const works = [running("a", "message:m1", { thread_id: "t1" }), work("b", "message:m2", { thread_id: "t2" }), running("continued", "message:m2", { thread: "t3" })]
  const questions = [question("q1", "t1"), question("q2", "t2"), question("q3", "t3")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works, questions })), { runs: [["m2", ["b", "continued"], [], ["q2", "q3"]], ["m1", ["a"], [], ["q1"]]], loose: [[], [], []] })
  const shared = [...works, running("later", "message:m2", { thread: "t1" })]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: shared, questions })).loose[2], ["q1"], "a session two requests ran on does not say which one asked")
  const unknown = [...works, running("routine", "schedule:daily:100", { thread_id: "t1" })]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: unknown, questions })).loose[2], ["q1"], "nor does one a work without a request ran on")
})

test("a work the bot starts after an answer continues the request that asked", () => {
  const messages = [message("m1"), reply("r1", "m1"), message("a-q1", { answers: "q1", text: "继续" }), message("a-settings", { answers: "settings", text: "允许" }), message("a-gone", { answers: "gone" })]
  const works = [
    work("first", "message:m1", { thread_id: "t1" }), work("resumed", "message:a-q1", { thread: "t1", thread_id: "t1" }), work("next", "work:resumed"),
    work("after-settings", "message:a-settings"), work("after-gone", "message:a-gone"),
  ]
  const questions = [question("q1", "t1"), question("settings", "provider-setup-1")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works, questions })), {
    runs: [["m1", ["first", "resumed", "next"], [], ["q1"]]],
    loose: [["after-settings", "after-gone"], [], ["settings"]],
  }, "the answer is not a request of its own, and the work it started does not hide where its question came from")
  const loop = [work("only", "message:a-q1", { thread_id: "t1" })]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: loop, questions })), { runs: [], loose: [["only"], [], ["q1", "settings"]] })
})

test("a run is active while a reply or a work of it is under way", () => {
  const messages = [message("m1"), reply("r1", "m1"), message("m2"), message("m3")]
  const works = [work("done", "message:m1"), work("other", "message:m2")]
  const active = (input: Partial<Parameters<typeof requestRuns>[0]>) => Object.fromEntries(requestRuns({ ...none, messages, works, ...input }).runs.map((run) => [run.message_id, run.active]))
  assert.deepEqual(active({}), { m2: false, m1: false })
  assert.deepEqual(active({ jobs: [job("message:m1", "running")] }), { m2: false, m1: true }, "the bot still replies to the request")
  assert.deepEqual(active({ jobs: [job("work:done", "queued")] }), { m2: false, m1: true }, "or to the result of one of its works")
  assert.deepEqual(active({ jobs: [job("message:m1", "completed"), job("work:done", "steered"), job("schedule:daily:100", "running"), job("message:m3", "running")] }), { m2: false, m1: false }, "a settled reply, another turn and a request with nothing under it mark no run")
  assert.deepEqual(active({ works: [...works, running("child", "work:done")] }), { m2: false, m1: true })
  assert.deepEqual(active({ works: [dispatch("not-taken", "message:m2", "dispatch_waiting"), work("taken", "message:m1", { state: "accepted", outcome: null })] }), { m2: true, m1: true })
  const settled = [work("failed", "message:m1", { outcome: "failed" }), work("unverified", "message:m1", { state: "unverified", outcome: null }), dispatch("refused", "message:m2", "dispatch_rejected")]
  assert.deepEqual(active({ works: settled, questions: [question("open", "t1")] }), { m2: false, m1: false }, "a work that ended, or that only the person can settle, is not under way")
})
