import { completeHistory } from './history-fixture.ts'
import assert from "node:assert/strict"
import test from "node:test"
import { parseAnswer, parseConversation, parseOpenWorks, parsePrimary, parseQuestions, parseTriageSettings } from "./model.ts"
import { triageBudgetResetLine, triageBudgetUsageLine, triageEventQueueLine, triageUnknownEventsNote } from "./labels.ts"
import { answerBody, answerLabel, approvalNote, attentionLabel, awaitsAnswer, browserTakeoverHint, bulkIgnoreConfirmAfterMs, bulkIgnoreLabels, bulkIgnoreSummary, questionCardCopy, questionFocusGoneInScope, questionFocusGoneInWork, questionFocusSyncPending, questionNoticeIds, declined, foldAnswers, heldApproval, openQuestions, placeByTime, projectName, questionInboxDismissible, questionInboxKey, questionMeta, questionParts, settledAnswer, settledLabel, sharedProject, workApproval } from "./questions.ts"

const about = { node: "worker", agent: "codex", session_id: "s", cwd: "/path/to/web/", summary: "改登录" }
const row = (question_id: string, created_at_ms: number, extra: Record<string, unknown> = {}) => ({
  question_id, conversation_id: "chat", bot: { bot_id: "bot", name: "Bot" }, severity: "attention", text: "要不要继续",
  target: { kind: 'bot_main', bot_id: 'bot' },
  choices: [{ label: "继续" }, { label: "看看" }], about, author: "gateway", created_at_ms, answer: null, ...extra,
})
const snapshot = (extra: Record<string, unknown>) => ({
  history_authority: "authority", history: completeHistory(),
  conversation: { conversation_id: "chat", title: "Bot", owner: "gateway", owner_epoch: 1 }, messages: [], works: [], deliveries: [],
  checks: [], local_node: "gateway", changes: [], overwritten: [], bot_settings: { skills: [], schedules: [], memory: [], memory_sync_conflicts: { items: [], has_more: false } }, sent: [], sent_coverage: { scope: 'main', omitted: 0 }, questions: [], sessions: [], ...extra,
})

test("questions parse from the list and the chat snapshot, and fail closed on shapes the web cannot show", () => {
  const [question, approval] = parseQuestions({ questions: [row("q1", 1), row("s1", 2, { about: { ...about, request_id: "r" } })] })
  assert.deepEqual(question.choices, [{ label: "继续" }, { label: "看看" }])
  const { choices: _, ...open } = row("q2", 3)
  assert.deepEqual(parseQuestions({ questions: [open] })[0].choices, [], "a question the node sent without choices is free text only")
  assert.equal(approval.about.request_id, "r")
  const answered = row("q2", 3, { answer: { message_id: "a-q2", text: "继续", author: "client", created_at_ms: 4 } })
  const chat = parseConversation(snapshot({
    questions: [answered],
    sessions: [{ node: "worker", agent: "codex", session_id: "s", cwd: "/w", summary: "改登录", muted: true, created_at_ms: 2 }],
    messages: [{ message_id: "a-q2", role: "user", text: "继续", author: "client", created_at_ms: 4, event_hash: "h", answers: "q2" }],
  }))
  assert.equal(chat.questions[0].answer?.text, "继续", "answered questions stay in the chat")
  assert.equal(chat.sessions[0].muted, true)
  assert.equal(chat.messages[0].answers, "q2")
  for (const bad of [
    { severity: "loud" },
    { about: null },
    { answer: { text: "继续" } },
    { choices: [{}] },
    { choices: [{ label: "继续", risk: "extreme" }] },
    { choices: [{ label: "继续", recommended: "yes" }] },
    { choices: [{ label: "A", recommended: true }, { label: "B", recommended: true }] },
    { attention: { kind: "approval", device_id: "worker" }, choices: [{ label: "允许本次", action: "allow_once", recommended: true }, { label: "拒绝", action: "deny" }] },
    { choices: [{ label: "允许本次", action: "allow_once" }, { label: "说明", recommended: true }] },
    { conversation_id: 1 },
    { conversation_id: null },
    { closed: "gone" },
  ])
    assert.throws(() => parseQuestions({ questions: [row("q", 1, bad)] }), Error, JSON.stringify(bad))
  const [structured] = parseQuestions({
    questions: [row("q-struct", 5, {
      choices: [
        { label: "灰度发布", description: "先切 10% 流量观察", recommended: true, risk: "low" },
        { label: "全量切流", description: "直接 100% 切换", risk: "high" },
      ],
    })],
  })
  assert.deepEqual(structured.choices, [
    { label: "灰度发布", description: "先切 10% 流量观察", recommended: true, risk: "low" },
    { label: "全量切流", description: "直接 100% 切换", risk: "high" },
  ])
  assert.throws(() => parseConversation(snapshot({ sessions: [{ node: "worker" }] })))
})

test("the primary bot comes with the bot list, and none before any exists", () => {
  assert.equal(parsePrimary({ bots: [], primary: "chat" }), "chat")
  assert.equal(parsePrimary({ bots: [], primary: null }), null)
  assert.throws(() => parsePrimary({ bots: [], primary: 1 }))
})

test("an answer result is the question's own message, or it is not trusted", () => {
  assert.deepEqual(parseAnswer({ status: "answered", message: { message_id: "a-q1", text: "继续" } }, "q1"), { status: "answered", text: "继续" })
  assert.deepEqual(parseAnswer({ status: "already_answered", message: { message_id: "a-q1", text: "停下" } }, "q1"), { status: "already_answered", text: "停下" })
  assert.throws(() => parseAnswer({ status: "queued", message: { message_id: "a-q1", text: "继续" } }, "q1"), /无法识别/)
  assert.throws(() => parseAnswer({ status: "answered", message: { message_id: "a-q2", text: "继续" } }, "q1"), /对不上/)
})

test("an answer is signed as one message per question", () => {
  assert.deepEqual(answerBody("q1", "继续"), { type: "message_posted", message_id: "a-q1", role: "user", text: "继续", report_results: true, answers: "q1" })
})

test("a question uses its first non-empty line as the decision and preserves the remaining paragraphs", () => {
  assert.deepEqual(questionParts("\n \r\n是否发布？\r\n已有检查通过。\r\n\r\n线上结果未知。\n"), { ask: "是否发布？", detail: "已有检查通过。\n\n线上结果未知。" })
  assert.deepEqual(questionParts("允许吗？"), { ask: "允许吗？", detail: "" })
  assert.deepEqual(questionParts("  \n"), { ask: "", detail: "" })
})

test("待处理 lists exactly the open questions, urgent first, then newest first", () => {
  const questions = parseQuestions({ questions: [row("old", 1), row("done", 3, { answer: { message_id: "a-done", text: "继续", author: "c", created_at_ms: 4 } }), row("new", 2), row("urgent", 0, { severity: "urgent" }),
    row("lost", 5, { about: { ...about, request_id: "r" }, closed: "request_lost" })] })
  assert.equal(questions[4].closed, "request_lost")
  assert.deepEqual(openQuestions(questions).map((question) => question.question_id), ["urgent", "new", "old"])
})

test("only ordinary questions can receive a private list receipt", () => {
  const parsed = (extra: Record<string, unknown> = {}) => parseQuestions({ questions: [row("q", 1, extra)] })[0]
  assert.equal(questionInboxDismissible(parsed()), true)
  assert.equal(questionInboxDismissible(parsed({ about: { ...about, request_id: "request" } })), false)
  assert.equal(questionInboxDismissible(parsed({ attention: { kind: "approval", device_id: "worker" } })), false)
  assert.equal(questionInboxDismissible(parsed({ choices: [{ label: "允许", action: "allow_once" }] })), false)
  assert.notEqual(questionInboxKey("chat", "q"), questionInboxKey("other", "q"))
})

test("an answer folds into its question instead of showing as a message", () => {
  const questions = parseQuestions({ questions: [row("q1", 1), row("q2", 2, { answer: { message_id: "a-q2", text: "停下", author: "c", created_at_ms: 3 } })] })
  const messages = [
    { message_id: "a-q1", text: "继续", answers: "q1" },
    { message_id: "a-q2", text: "停下", answers: "q2" },
    { message_id: "a-gone", text: "别处的回答", answers: "gone" },
    { message_id: "m", text: "普通消息" },
  ]
  const { answers, hidden } = foldAnswers(messages, questions)
  assert.deepEqual([...answers], [["q2", "停下"], ["q1", "继续"]])
  assert.deepEqual([...hidden], ["a-q1", "a-q2"], "an answer whose question is not on screen still shows")
})

test("questions and hand-offs sit where they happened in the chat", () => {
  const messages = [{ message_id: "m1", created_at_ms: 10 }, { message_id: "m2", created_at_ms: 20 }]
  const { before, rest } = placeByTime(messages, [{ id: "late", created_at_ms: 25 }, { id: "b", created_at_ms: 15 }, { id: "a", created_at_ms: 12 }, { id: "first", created_at_ms: 5 }])
  assert.deepEqual(before.get("m1")?.map((item) => item.id), ["first"])
  assert.deepEqual(before.get("m2")?.map((item) => item.id), ["a", "b"])
  assert.deepEqual(rest.map((item) => item.id), ["late"])
  const ranked = [{ message_id: "m1", created_at_ms: 10 }, { message_id: "m2", created_at_ms: 20 }, { message_id: "r1", created_at_ms: 15 }, { message_id: "m3", created_at_ms: 20 }, { message_id: "m4", created_at_ms: 30 }]
  const placed = placeByTime(ranked, [{ id: "tie", created_at_ms: 20 }, { id: "x", created_at_ms: 12 }, { id: "y", created_at_ms: 12 }, { id: "at-first", created_at_ms: 10 }, { id: "after", created_at_ms: 30 }])
  assert.deepEqual([...placed.before].map(([id, items]) => [id, items.map((item) => item.id)]), [["m2", ["at-first", "x", "y"]], ["m4", ["tie"]]], "an aside written with a message goes after it; a ranked message earlier in time is not a later one; equal times keep their order")
  assert.deepEqual(placed.rest.map((item) => item.id), ["after"])
  assert.deepEqual(placeByTime([], [{ id: "b", created_at_ms: 2 }, { id: "a", created_at_ms: 1 }]).rest.map((item) => item.id), ["a", "b"])
  let seed = 7
  const next = (limit: number) => (seed = seed * 48271 % 2147483647) % limit
  for (let round = 0; round < 200; round += 1) {
    const rows = Array.from({ length: next(12) }, (_, index) => ({ message_id: `m${index}`, created_at_ms: next(40) }))
    const asides = Array.from({ length: next(12) }, (_, index) => ({ id: `q${index}`, created_at_ms: next(44) }))
    const expected = new Map<string, string[]>(), rest: string[] = []
    for (const item of [...asides].sort((a, b) => a.created_at_ms - b.created_at_ms)) {
      const found = rows.find((message) => message.created_at_ms > item.created_at_ms)
      if (found) expected.set(found.message_id, [...expected.get(found.message_id) ?? [], item.id])
      else rest.push(item.id)
    }
    const actual = placeByTime(rows, asides)
    assert.deepEqual([...actual.before].map(([id, items]) => [id, items.map((item) => item.id)]), [...expected])
    assert.deepEqual(actual.rest.map((item) => item.id), rest)
  }
  assert.equal(projectName("/path/to/web/"), "web")
  assert.equal(projectName("C:\\code\\api"), "api")
  const nodes = [{ device_id: "mac", capabilities: { manager: null, manager_state: null, relay: false, roots: ["/Users/me/demo-project/", "/srv/api"] } }]
  assert.deepEqual(sharedProject("workspace-1/", "mac", nodes), { name: "demo-project", path: "/Users/me/demo-project/" }, "a device's own folder shows by its name")
  assert.deepEqual(sharedProject("workspace-2/web/src", "mac", nodes), { name: "src", path: "/srv/api/web/src" })
  assert.equal(sharedProject("workspace-3/x", "mac", nodes).name, "x", "a folder the device no longer lists keeps the shared path")
  assert.equal(sharedProject("workspace-1", "other", nodes).name, "workspace-1")
})

test("questions go to the web, or to the web and Grok; nothing else", () => {
  const status = { budget: { day: "2026-10-30", used: 100, limit: 100, retry_at_ms: 1793404800000, paused_reason: "budget_exhausted" }, pending_events: 2, inflight_events: 0, unknown_events: 1 }
  const settings = (default_outlet: string) => ({ default_outlet, projects: [], webhook_url: null, scan_codex_sessions: false, codex_sessions: null, webhook_secret_set: false, decision_url: "", device_id: "d", decision_tokens: [], outbox: { pending: 0, delivered: 0, dead: 0 }, status })
  assert.equal(parseTriageSettings(settings("both")).default_outlet, "both")
  assert.equal(parseTriageSettings(settings("record")).default_outlet, "record")
  for (const old of ["webhook", "off"]) assert.throws(() => parseTriageSettings(settings(old)), /无法识别/)
  assert.deepEqual(parseTriageSettings(settings("record")).status, status)
  assert.throws(() => parseTriageSettings({ ...settings("record"), status: { ...status, budget: { ...status.budget, paused_reason: "retry" } } }), /暂停原因无法识别/)
  assert.throws(() => parseTriageSettings({ ...settings("record"), status: { ...status, unknown_events: -1 } }), /数字不对/)
  const parsed = parseTriageSettings(settings("record")).status
  assert.equal(triageBudgetUsageLine(parsed.budget), "分诊今日已用 100 / 100 次")
  assert.equal(triageBudgetResetLine(parsed.budget), `今日额度已用完，分诊暂停，${new Date(parsed.budget.retry_at_ms).toLocaleString("zh-CN")}后恢复。`)
  assert.equal(triageBudgetResetLine({ ...parsed.budget, paused_reason: null }), `额度重置时间：${new Date(parsed.budget.retry_at_ms).toLocaleString("zh-CN")}。`)
  assert.equal(triageEventQueueLine(parsed), "待审阅 2 · 审阅中 0 · 待确认 1")
  assert.equal(triageUnknownEventsNote, "结果待确认的事件不会自动重试。")
})

test("an answer replaced by another side's says so instead of vanishing", () => {
  assert.equal(settledAnswer(undefined, undefined), undefined, "an open question has nothing settled")
  assert.deepEqual(settledAnswer(undefined, "继续"), { text: "继续", elsewhere: false, beaten: false }, "this browser's answer shows before the network has it")
  assert.deepEqual(settledAnswer("继续", "继续"), { text: "继续", elsewhere: false, beaten: false })
  assert.deepEqual(settledAnswer("停下", undefined), { text: "停下", elsewhere: false, beaten: false }, "an answer given elsewhere with nothing tried here")
  assert.deepEqual(settledAnswer("停下", "继续"), { text: "停下", elsewhere: true, beaten: true }, "the other side's answer won the race")
  assert.deepEqual(settledAnswer("停下", undefined, "phone", "web"), { text: "停下", elsewhere: true, beaten: false }, "a card mounted later still sees another device signed the answer")
  assert.deepEqual(settledAnswer("停下", undefined, "web", "web"), { text: "停下", elsewhere: false, beaten: false }, "this device's own answer reads as answered")
  assert.deepEqual(settledAnswer(undefined, "继续", "phone", "web"), { text: "继续", elsewhere: false, beaten: false }, "nothing stands yet, so no author to compare")
  assert.deepEqual(settledAnswer("继续", "继续", "phone", "web"), { text: "继续", elsewhere: true, beaten: false }, "the same words written first on another device read as its answer, without a warning")
})

test("only an open question waits on the person: a closed one is no count and no reason to hide 思考中", () => {
  const questions = parseQuestions({ questions: [row("open", 1), row("lost", 2, { about: { ...about, request_id: "r" }, closed: "request_lost" }),
    row("done", 3, { answer: { message_id: "a-done", text: "继续", author: "c", created_at_ms: 4 } }), row("here", 5), row("chat", 6)] })
  const waiting = questions.filter((question) => awaitsAnswer(question, { here: "继续" }, new Map([["chat", "停下"]])))
  assert.deepEqual(waiting.map((question) => question.question_id), ["open"])
})

test("an approval card names the task its request holds and leaves the device this screen goes through unnamed", () => {
  const works = parseOpenWorks({ works: [
    {
      dispatcher: 'gateway', call_ref: 'dispatch',
      continues: null, parent: null,
      thread: null, phase: null, dispatched_at_ms: 0, finished_at_ms: null,
      work_id: "w-done", conversation_id: "chat", thread_id: "s", trigger: "t", target_node: "worker", cwd: "/w", title: "旧的", prompt: "p", state: "finished", summary: "", outcome: "completed", result_text: "", failure_reason: null, kind: "codex", resolved: { provider: "codex", model: null } },
    {
      dispatcher: 'gateway', call_ref: 'dispatch',
      continues: null, parent: null,
      thread: null, phase: null, dispatched_at_ms: 0, finished_at_ms: null,
      work_id: "w1", conversation_id: "chat", thread_id: "s", trigger: "t", target_node: "worker", cwd: "/w", title: "", prompt: "p", state: "running", summary: "", outcome: null, result_text: "", failure_reason: null, kind: "codex", resolved: { provider: "codex", model: null } },
  ] })
  const bots = [{ bot_id: "bot", conversation_id: "chat" }]
  const [approval, question] = parseQuestions({ questions: [row("s1", 1, { about: { ...about, request_id: "r" } }), row("q1", 2)] })
  assert.deepEqual(questionMeta(approval, works, bots, "worker"), { approval: true, task: { bot_id: "bot", work_id: "w1", title: "任务" }, local: true })
  assert.deepEqual(questionMeta(approval, works, bots, "gateway"), { approval: true, task: { bot_id: "bot", work_id: "w1", title: "任务" }, local: false })
  assert.equal(questionMeta(approval, works, [], "worker").task, null, "a task whose bot is gone has nowhere to link")
  assert.deepEqual(questionMeta(question, works, bots, "gateway"), { approval: false, task: null, local: false }, "a plain question holds no task")
})

test("a refused request reads as refused, never as agreed", () => {
  for (const answer of ["拒绝", "不允许", "No", "deny", "拒绝，先别改"]) assert.ok(declined(answer), answer)
  for (const answer of ["允许", "同意", "nothing to add", "继续"]) assert.ok(!declined(answer), answer)
  assert.equal(answerLabel("拒绝"), "已拒绝")
  assert.equal(answerLabel("拒绝，先别改"), "已拒绝 · 拒绝，先别改")
  assert.equal(answerLabel("允许"), "已回答 · 允许")
})

test("a held approval reads 忽略 and the person's own words as a refusal and keeps the words only as the reason", () => {
  const [approval, question, denyOnly] = parseQuestions({ questions: [
    row("s1", 1, { about: { ...about, request_id: "r" }, target: { kind: "work", work_id: "w1" }, choices: [{ label: "允许本次", action: "allow_once" }, { label: "拒绝", action: "deny" }] }),
    row("q1", 2),
    row("s2", 3, { about: { ...about, request_id: "r2" }, choices: [{ label: "拒绝", action: "deny" }] }),
  ] })
  assert.ok(heldApproval(approval) && !heldApproval(question) && heldApproval(denyOnly))
  assert.deepEqual(settledLabel(approval, "允许本次"), { label: "已回答 · 允许本次", mark: "answered" })
  assert.deepEqual(settledLabel(approval, "拒绝"), { label: "已拒绝", mark: "declined" })
  assert.deepEqual(settledLabel(approval, "忽略"), { label: "已忽略", mark: "ignored" })
  assert.deepEqual(settledLabel(approval, "先跑测试"), { label: "已拒绝 · 先跑测试", mark: "declined" })
  assert.deepEqual(settledLabel(question, "先跑测试"), { label: "已回答 · 先跑测试", mark: "answered" }, "an ordinary question's words are an answer")
  assert.equal(approvalNote(approval), "只允许这一次；自己写回答或直接发新消息都算拒绝。")
  assert.equal(approvalNote(denyOnly), null, "an approval that cannot be allowed has no note")
  assert.equal(approvalNote(question), null)
})

test('typed attention preserves the required device and distinguishes browser takeover from approval', () => {
  const [takeover, approval] = parseQuestions({ questions: [row('takeover', 1, { attention: { kind: 'browser_takeover', device_id: 'worker' } }), row('approval', 2, { attention: { kind: 'approval', device_id: 'worker' } })] })
  assert.equal(attentionLabel(takeover), '需要接管浏览器')
  assert.equal(takeover.attention?.device_id, 'worker')
  assert.equal(questionMeta(approval, [], [], 'worker').approval, true)
  assert.throws(() => parseQuestions({ questions: [row('bad', 1, { attention: { kind: 'automatic_browser', device_id: 'worker' } })] }))
})

test('question details keep labels as readable text', () => {
  assert.deepEqual(questionParts('要运行这个命令吗？\n\n命令：npm test\n在项目里'), { ask: '要运行这个命令吗？', detail: '命令：npm test\n在项目里' })
  assert.deepEqual(questionParts('继续吗？'), { ask: '继续吗？', detail: '' })
})

test("work approval belongs to an unfinished work in the same Bot, target device and session", () => {
  const [work] = parseOpenWorks({ works: [{
    dispatcher: 'gateway', call_ref: 'dispatch',
    continues: null, parent: null,
    thread: null, phase: null, dispatched_at_ms: 0, finished_at_ms: null,
    work_id: "new", conversation_id: "chat", trigger: "m", target_node: "worker", cwd: "/w", title: "新任务", prompt: "p", state: "running", summary: "", outcome: null, result_text: "", failure_reason: null, thread_id: "s", resolved: { provider: "codex", model: null } }] })
  const [approval] = parseQuestions({ questions: [row("approval", 2, { about: { ...about, request_id: "request" } })] })
  const input = { work, conversationId: "chat", questions: [approval], answered: {} }
  assert.equal(workApproval(input), approval)
  assert.equal(workApproval({ ...input, work: { ...work, work_id: "old", state: "finished", outcome: "completed" } }), undefined)
  assert.equal(workApproval({ ...input, work: { ...work, state: "finished" } }), undefined)
  assert.equal(workApproval({ ...input, answered: { approval: "继续" } }), undefined)
  assert.equal(workApproval({ ...input, conversationId: "other-bot" }), undefined)
  assert.equal(workApproval({ ...input, work: { ...work, target_node: "other-device" } }), undefined)
  assert.equal(workApproval({ ...input, work: { ...work, thread_id: "other-session" } }), undefined)
  assert.equal(workApproval({ ...input, questions: parseQuestions({ questions: [row("approval", 2)] }) }), undefined, "a question without a held request is not an approval")
  assert.equal(workApproval({ ...input, questions: [{ ...approval, closed: "request_lost" }] }), undefined)
  assert.equal(workApproval({ ...input, questions: [{ ...approval, answer: { message_id: "a", text: "继续", author: "me", created_at_ms: 3 } }] }), undefined)
})

test("ignoring many at once says first how many approvals it declines, then how it ended", () => {
  const [plain, approval] = parseQuestions({ questions: [row("q1", 1), row("a1", 2, { about: { ...about, request_id: "r" }, attention: { kind: "approval", device_id: null }, choices: [{ label: "允许本次", action: "allow_once" }, { label: "拒绝", action: "deny" }] })] })
  assert.deepEqual(bulkIgnoreLabels([plain]), { ask: "全部忽略（1）", confirm: "确认忽略 1 个", consequence: "忽略后不能撤回。" })
  assert.deepEqual(bulkIgnoreLabels([plain, approval]), { ask: "全部忽略（2）", confirm: "确认忽略 2 个", consequence: "其中 1 个审批会被拒绝，忽略后不能撤回。" })
  assert.equal(bulkIgnoreSummary({ ignored: 3, closed: 0, failed: 0 }), "已忽略 3 个问题。")
  assert.equal(bulkIgnoreSummary({ ignored: 2, closed: 1, failed: 1 }), "已忽略 2 个问题，1 个已失效，已关闭，1 个没成功，可以再试一次。")
  assert.equal(bulkIgnoreSummary({ ignored: 0, closed: 0, failed: 0 }), "没有需要忽略的问题。")
  assert.equal(questionCardCopy.sending, "正在发送")
  assert.equal(questionCardCopy.undelivered, "没确认送达")
  assert.equal(questionCardCopy.retry, "再试")
  assert.equal(questionCardCopy.expired, "已失效")
  assert.equal(questionCardCopy.yourAnswer, "你的回答")
  assert.equal(questionCardCopy.orWrite, "或者自己写回答")
  assert.equal(questionCardCopy.writeAnswer, "写下你的回答")
  assert.equal(questionCardCopy.sendAnswer, "发送回答")
  assert.equal(questionCardCopy.openTask, "打开所属任务")
  assert.equal(questionCardCopy.answeredElsewhere("停下"), "已由另一端回答：停下")
  assert.equal(questionCardCopy.recommended, "推荐")
  assert.equal(questionCardCopy.highRisk, "高风险")
  assert.equal(questionCardCopy.mediumRisk, "中风险")
  assert.equal(browserTakeoverHint, "请在运行设备的浏览器中完成操作，确认结果后再回来回答。")
  assert.equal(bulkIgnoreConfirmAfterMs, 400)
  assert.equal(questionFocusSyncPending, "最近记录尚未同步完，原问题状态待确认。")
  assert.equal(questionFocusGoneInWork, "原问题已不在这个工作的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。")
  assert.equal(questionFocusGoneInScope(true), "原问题已不在当前频道的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。")
  assert.equal(questionFocusGoneInScope(false), "原问题已不在当前任务的待处理记录中。请查看这里的最新结果，旧提醒不会再次执行。")
  const notices = [
    { notification_id: "n1", kind: "question", focus: "question:q1" }, { notification_id: "n2", kind: "question", focus: "question:other" },
    { notification_id: "n3", kind: "manager_response", focus: "question:q1" }, { notification_id: "n4", kind: "question" },
  ]
  assert.deepEqual(questionNoticeIds(notices, [plain]), ["n1"], "only the notices of the listed questions")
})
