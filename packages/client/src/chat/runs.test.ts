import assert from "node:assert/strict"
import test from "node:test"
import { shownState, taskActive } from "../workspace/labels.ts"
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
// With its device online and the connection up, a work runs as its record says.
type Input = Parameters<typeof requestRuns<WorkRecord, { message_id: string; trigger?: string }, ReturnType<typeof question>>>[0]
const none: Input = { messages: [], works: [], sent: [], questions: [], jobs: [], underWay: (item) => taskActive(shownState(item)) }

test("works sit under the request that started them, newest first", () => {
  const messages = [message("m1", { text: "  重做登录页\n并发到测试环境 " }), reply("r1", "m1"), message("m2", { text: "", attachments: [{ hash: "a", size: 1, name: "日志.txt" }, { hash: "b", size: 1, name: "截图.png" }] }), message("m3", { text: "  " })]
  const result = requestRuns({ ...none, messages, works: [work("a", "message:m1"), work("b", "message:m2"), work("c", "message:m1"), work("d", "message:m3")] })
  assert.deepEqual(shape(result), { runs: [["m3", ["d"], [], []], ["m2", ["b"], [], []], ["m1", ["c", "a"], [], []]], loose: [[], [], []] }, "requests by the chat's order, not by clocks; a run's works newest first")
  assert.deepEqual(result.runs.map((run) => [run.text, run.files]), [["消息", false], ["日志.txt、截图.png", true], ["重做登录页\n并发到测试环境", false]], "a request of files alone reads as their names, an empty one as 消息")
  assert.equal(result.runs[0].created_at_ms, 1)
})

test("a follow-up work leads back through the works before it to the person's message", () => {
  const messages = [message("m1"), reply("r1", "m1")]
  const works = [work("root", "message:m1"), work("after-result", "work:root"), work("by-task", "task:after-result"), work("deep", "work:by-task")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works })), { runs: [["m1", ["deep", "by-task", "after-result", "root"], [], []]], loose: [[], [], []] })
  const broken = [work("a", "work:b"), work("b", "task:a"), work("lost", "work:gone"), work("ok", "message:m1")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: broken })), { runs: [["m1", ["ok"], [], []]], loose: [["lost", "b", "a"], [], []] }, "a cycle or a missing work ends nowhere")
})

test("what no recorded field ties to a request of the person stays loose", () => {
  const messages = [message("m1"), reply("r1", "m1"), message("from-bot", { role: "bot" }), reply("routine", "schedule:daily:100")]
  const works = [work("ok", "message:m1"), work("unloaded", "message:older"), work("by-reply", "message:r1"), work("by-bot", "bot_message:from-bot"), work("by-schedule", "schedule:daily:100"), work("after-schedule", "work:by-schedule"), work("untagged", "")]
  const sent = [{ message_id: "s1" }, { message_id: "s2", trigger: "work:ok" }, { message_id: "s3", trigger: "bot_message:from-bot" }]
  const questions = [question("settings", "provider-setup-1"), question("other-device", "t-ok", "mini")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: [...works, running("on", "message:m1", { thread_id: "t-ok" })], sent, questions })), {
    runs: [["m1", ["on", "ok"], ["s2"], []]],
    loose: [["untagged", "after-schedule", "by-schedule", "by-bot", "by-reply", "unloaded"], ["s3", "s1"], ["other-device", "settings"]],
  }, "a sent message joins a run only through a trigger; a question only through its work's device and session")
  assert.deepEqual(requestRuns(none), { runs: [], loose: { works: [], sent: [], questions: [] } })
})

test("a question belongs to the request of the work whose session asked it", () => {
  const messages = [message("m1"), message("m2")]
  const works = [running("a", "message:m1", { thread_id: "t1" }), work("b", "message:m2", { thread_id: "t2" }), running("continued", "message:m2", { thread: "t3" })]
  const questions = [question("q1", "t1"), question("q2", "t2"), question("q3", "t3")]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works, questions })), { runs: [["m2", ["continued", "b"], [], ["q3", "q2"]], ["m1", ["a"], [], ["q1"]]], loose: [[], [], []] })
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
    runs: [["m1", ["next", "resumed", "first"], [], ["q1"]]],
    loose: [["after-gone", "after-settings"], [], ["settings"]],
  }, "the answer is not a request of its own, and the work it started does not hide where its question came from")
  const loop = [work("only", "message:a-q1", { thread_id: "t1" })]
  assert.deepEqual(shape(requestRuns({ ...none, messages, works: loop, questions })), { runs: [], loose: [["only"], [], ["settings", "q1"]] })
})

test("cyclic cross-session question chains resolve identically regardless of work order", () => {
  const messages = [message("m0"), message("a-q1", { answers: "q1" }), message("a-q2", { answers: "q2" })]
  const wa = work("wa", "message:m0", { thread_id: "s1" })
  const wb = work("wb", "message:a-q1", { thread_id: "s2" })
  const wc = work("wc", "message:a-q2", { thread_id: "s1" })
  const questions = [question("q1", "s1"), question("q2", "s2")]
  for (const ordered of [
    [wa, wb, wc],
    [wb, wa, wc],
    [wc, wb, wa],
    [wa, wc, wb],
    [wc, wa, wb],
    [wb, wc, wa],
  ]) {
    const result = shape(requestRuns({ ...none, messages, works: ordered, questions }))
    assert.deepEqual(result.runs.map(([id, , , qs]) => [id, qs]), [["m0", ["q2"]]])
    assert.deepEqual(result.loose[2], ["q1"])
  }
})

test("a run is active while a reply or a work of it is really under way", () => {
  const messages = [message("m1"), reply("r1", "m1"), message("m2"), message("m3")]
  const works = [work("done", "message:m1"), work("other", "message:m2")]
  const active = (input: Partial<Input>) => Object.fromEntries(requestRuns({ ...none, messages, works, ...input }).runs.map((run) => [run.message_id, run.active]))
  assert.deepEqual(active({}), { m2: false, m1: false })
  assert.deepEqual(active({ jobs: [job("message:m1", "running")] }), { m2: false, m1: true }, "the bot still replies to the request")
  assert.deepEqual(active({ jobs: [job("work:done", "queued")] }), { m2: false, m1: true }, "or to the result of one of its works")
  assert.deepEqual(active({ jobs: [job("message:m1", "completed"), job("work:done", "steered"), job("schedule:daily:100", "running"), job("message:m3", "running")] }), { m2: false, m1: false }, "a settled reply, another turn and a request with nothing under it mark no run")
  assert.deepEqual(active({ works: [...works, running("child", "work:done")] }), { m2: false, m1: true })
  assert.deepEqual(active({ works: [dispatch("not-taken", "message:m2", "dispatch_waiting"), work("taken", "message:m1", { state: "accepted", outcome: null })] }), { m2: true, m1: true })
  const settled = [work("failed", "message:m1", { outcome: "failed" }), work("unverified", "message:m1", { state: "unverified", outcome: null }), dispatch("refused", "message:m2", "dispatch_rejected")]
  assert.deepEqual(active({ works: settled, questions: [question("open", "t1")] }), { m2: false, m1: false }, "a work that ended, or that only the person can settle, is not under way")
  const shown = [running("stale", "message:m1"), dispatch("away", "message:m2", "dispatch_waiting")]
  assert.deepEqual(active({ works: shown, underWay: () => false }), { m2: false, m1: false }, "a work the screen shows as stale, or as waiting for an offline device, marks no run")
  assert.deepEqual(active({ works: shown, underWay: (item) => item.work_id === "away", jobs: [job("message:m1", "running")] }), { m2: true, m1: true }, "while its reply runs, the request does")
})

test("a deep chain of answers stays with the original request without overflowing the stack", () => {
  const count = 12_000
  const messages = [message("root")]
  const works: WorkRecord[] = []
  const questions: ReturnType<typeof question>[] = []
  for (let i = 0; i < count; i++) {
    works.push(work(`w${i}`, i ? `message:a${i}` : "message:root", { thread_id: `s${i}` }))
    questions.push(question(`q${i}`, `s${i}`))
    messages.push(message(`a${i + 1}`, { answers: `q${i}` }))
  }
  const { runs, loose } = requestRuns({ ...none, messages, works, questions })
  assert.equal(runs.length, 1)
  assert.equal(runs[0].message_id, "root")
  assert.deepEqual(runs[0].works, works.reverse())
  assert.deepEqual(runs[0].questions, questions.reverse())
  assert.deepEqual(loose, { works: [], sent: [], questions: [] })
})

test("repeated answers in one session agree only when its other triggers agree", () => {
  const messages = [message("root"), message("other")]
  const works = [work("first", "message:root", { thread_id: "s" })]
  const questions = Array.from({ length: 12 }, (_, i) => question(`q${i}`, "s"))
  for (const { question_id } of questions) {
    messages.push(message(question_id, { answers: question_id }))
    works.push(work(question_id, `message:${question_id}`, { thread_id: "s" }))
  }
  const input = { ...none, messages, works, questions }
  const { runs } = requestRuns(input)
  assert.equal(runs.length, 1)
  assert.equal(runs[0].message_id, "root")
  assert.equal(runs[0].questions.length, questions.length)
  assert.equal(runs[0].works.length, works.length)
  for (const trigger of ["message:other", "message:missing"]) {
    const mixed = [...works, work("extra", trigger, { thread_id: "s" })]
    assert.deepEqual(requestRuns({ ...input, works: mixed }).loose.questions, [...questions].reverse())
  }
})

test("answers stay grouped when a different session started the chain", () => {
  const messages = [message("root")]
  const works = [work("first", "message:root", { thread_id: "original" })]
  const questions = [question("start", "original")]
  for (let i = 0; i < 12; i++) {
    messages.push(message(`a${i}`, { answers: questions[i].question_id }))
    works.push(work(`w${i}`, `message:a${i}`, { thread_id: "next" }))
    questions.push(question(`q${i}`, "next"))
  }
  const { runs } = requestRuns({ ...none, messages, works, questions })
  assert.equal(runs.length, 1)
  assert.equal(runs[0].message_id, "root")
  assert.deepEqual(runs[0].questions, questions.reverse())
  assert.deepEqual(runs[0].works, works.reverse())
})

test("a cross-session cycle keeps an independent answer chain grouped in either order", () => {
  const messages = [message("root"), message("b", { answers: "b" }), message("c", { answers: "c" })]
  const questions = [question("b", "b"), question("c", "c")]
  const works = [work("first", "message:root", { thread_id: "a" })]
  for (let i = 0; i < 12; i++) {
    messages.push(message(`a${i}`, { answers: `a${i}` }))
    questions.push(question(`a${i}`, "a"))
    works.push(work(`w${i}`, `message:a${i}`, { thread_id: "a" }))
  }
  const fromA = work("from-a", "message:a0", { thread_id: "b" })
  const fromC = work("from-c", "message:c", { thread_id: "b" })
  for (const pair of [[fromA, fromC], [fromC, fromA]]) {
    const all = [...works, ...pair, work("from-b", "message:b", { thread_id: "c" })]
    const { runs, loose } = requestRuns({ ...none, messages, questions, works: all })
    assert.equal(runs.length, 1)
    assert.equal(runs[0].message_id, "root")
    assert.deepEqual(loose.questions.map(q => q.question_id), ["b"])
    assert.deepEqual(loose.works.map(w => w.work_id), ["from-b"])
  }
})
