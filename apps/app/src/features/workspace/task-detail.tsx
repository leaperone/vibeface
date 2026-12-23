import { Markdown } from "@/components/app/markdown"
import { Elapsed } from "@/features/workspace/elapsed.tsx"
import { PromptInput } from "@/components/arc/conversation-composer"
import { BusyIcon,DetailRow,Details,EmptyState,InlineError,StatusPill,toast,useAction,type Tone } from "@/components/arc/product-kit"
import { RoutedAction } from "@/components/arc/routed-action"
import taskStyles from "@/components/arc/task-compositions.module.css"
import { providerIcons } from "@/features/devices/ai-settings"
import { CopyDiagnostics } from "@/features/identity/device-controls"
import { cn } from "@/lib/utils"
import { Link,useNavigate } from "@tanstack/react-router"
import { promptIntent } from "@vibeface/client/chat/protocol.ts"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { outcomeUnknown,rawError,taskFailureFallback,workFailure } from "@vibeface/client/lib/errors.ts"
import { providerNames } from "@vibeface/client/lib/node.ts"
import { botCopy,folderLabels } from "@vibeface/client/workspace/bot-settings.ts"
import { useWorkspace } from "@vibeface/client/workspace/context.tsx"
import { activityCopy,agentLaneLabels,confirmText,fixOnDevice,fixOnDeviceLabel,followUp,followUpRequest,nodeName,parseSummarySteps,progressLabel,promptSummary,queueHoldLabels,recentRecordsNotice,schedulerStatus,shownState,staleTaskLabel,summaryStepLabels,taskActive,taskAgent,taskLabel,taskProgress,taskStale,workComposerCopy,workCopy,workFollowUpActionLabel,workStopLabel,type FollowUp,type SummaryStep } from "@vibeface/client/workspace/labels.ts"
import { workChecks,type WorkCheck } from "@vibeface/client/workspace/model.ts"
import { projectName,questionFocusGoneInWork,questionFocusSyncPending,workApproval } from "@vibeface/client/workspace/questions.ts"
import type { WorkDetail } from '@vibeface/client/workspace/types.ts'
import { subagentToolLabels, subagentUsageLabel } from '@vibeface/client/workspace/labels.ts'
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Drawer,DrawerContent } from "@vibeface/uiarc/drawer/drawer.tsx"
import { Bot,ChevronLeft,Circle,CircleAlert,CircleCheck,CircleDot,CircleQuestionMark,CircleStop,FolderOpen,Laptop,Link2,ListChecks,Play,RotateCw,SearchCheck,Settings,X } from "lucide-react"
import { useEffect,useId,useRef,useState,useSyncExternalStore } from "react"
import { ActionButton } from "./present"
import { QuestionCard } from "./question-card"
import { BackOnline } from "./task-activity"
import { InputQueue,WorkspaceInputStatus } from "./workspace-chat"

const tone = (state: string): Tone => state === "failed" ? "danger" : state === "completed" ? "success" : ["waiting", "awaiting_confirmation"].includes(state) ? "warning" : taskActive(state) ? "info" : "neutral"
type ComposerDraft = { text: string; files: File[]; workId: string; conversationId: string }

// The route change unmounts the panel, so focus would otherwise drop to <body>. Module scope keeps the ref stable across renders.
function holdFocus(node: HTMLElement | null) {
  if (!node) return
  const opener = node.ownerDocument.activeElement
  node.focus({ preventScroll: true })
  return () => {
    const target = opener instanceof HTMLElement && opener !== node.ownerDocument.body && opener.isConnected ? opener : node.ownerDocument.getElementById("main")
    target?.focus({ preventScroll: true })
  }
}

// Below lg the panel covers the chat, so it is a modal; beside the chat it is not. Same query as the lg: classes.
const WIDE = "(min-width: 1024px)"
const followWidth = (change: () => void) => {
  const query = window.matchMedia(WIDE)
  query.addEventListener("change", change)
  return () => query.removeEventListener("change", change)
}

/**
 * /b/:botId/work/:workId — side panel beside the chat on wide screens, an overlay on tablets, full screen on phones.
 * `from`: opened from 待处理 or 任务, so leaving returns to that list instead of to the chat.
 */
export function TaskDetail({ botId, workId, from, focus }: { botId: string; workId: string; from?: "home"; focus?: string }) {
  const workspace = useWorkspace()
  const { directory } = useDevice()
  const action = useAction()
  const routeActive = useRef(true)
  useEffect(() => { routeActive.current = true; return () => { routeActive.current = false } }, [])
  const lookup = { nodes: workspace.nodes, directory }
  const bot = workspace.bots.find((item) => item.bot_id === botId)
  const conversationId = bot?.conversation_id
  const [detail, setDetail] = useState<{ generation: number; value: WorkDetail } | null>(null)
  const [readError, setReadError] = useState<{ generation: number; conversationId: string; workId: string; cause: unknown } | null>(null)
  const [retry, setRetry] = useState(0)
  const latest = useRef(workspace)
  latest.current = workspace
  useEffect(() => {
    const current = latest.current
    if (!conversationId || !current.connectionOnline) return
    let alive = true
    setReadError(null)
    void current.readWork({ conversation_id: conversationId, work_id: workId }).then((value) => {
      if (alive && current.isCurrent()) setDetail({ generation: current.generation, value })
    }, (cause: unknown) => {
      if (alive && current.isCurrent()) setReadError({ generation: current.generation, conversationId, workId, cause })
    })
    return () => { alive = false }
  }, [conversationId, workId, workspace.generation, workspace.connectionOnline, workspace.data, workspace.openWorks, retry])
  const loaded = detail?.generation === workspace.generation && detail.value.work.conversation_id === conversationId && detail.value.work.work_id === workId ? detail.value : null
  const readFailure = readError?.generation === workspace.generation && readError.conversationId === conversationId && readError.workId === workId ? readError.cause : null
  const work = loaded ? { ...loaded.work, target: loaded.work.target ?? undefined } : undefined
  // A running turn held on an approval reads as 需要你同意, as in the chat, and the question is answered right here.
  const asking = work ? workApproval({ work, conversationId: work.conversation_id, questions: workspace.questions, answered: workspace.answered }) : undefined
  const focusQuestion = focus?.startsWith('question:') ? focus.slice(9) : null
  const originalQuestion = focusQuestion && work ? workspace.questions.find((question) => question.question_id === focusQuestion && question.conversation_id === work.conversation_id && question.target?.kind === 'work' && question.target.work_id === work.work_id) : null
  const question = focusQuestion ? originalQuestion : asking
  const questionRef = useRef<HTMLDivElement>(null)
  useEffect(() => { if (focusQuestion) questionRef.current?.scrollIntoView({ block: 'center' }) }, [focusQuestion, question?.question_id, work?.work_id])
  const shown = work ? shownState(work, workspace.nodes) : ""
  const state = shown === "running" && asking ? "waiting" : shown
  const [confirming, setConfirming] = useState(false)
  const [input, setInput] = useState('')
  const [files, setFiles] = useState<File[]>([])
  const [sendError, setSendError] = useState<unknown>(null)
  const draftRef = useRef<ComposerDraft>({ text: input, files, workId, conversationId: conversationId ?? '' })
  if (draftRef.current.text !== input || draftRef.current.files !== files || draftRef.current.workId !== workId || draftRef.current.conversationId !== (conversationId ?? '')) draftRef.current = { text: input, files, workId, conversationId: conversationId ?? '' }
  const draft = draftRef.current
  const savingDrafts = useRef(new Set<ComposerDraft>())
  // Its device cannot say whether it finished, so the person settles it here; nothing is re-run.
  const check = work && state === "awaiting_confirmation" ? workChecks([work], workspace.nodes).find((item): item is WorkCheck => item.kind === "work") : undefined
  const settle = (choice: "completed" | "interrupted") => async () => { if (!check) return; await workspace.resolveCheck(check, choice, ""); toast(choice === "completed" ? "已记为做完" : "已记为没做完", { tone: "success" }) }
  const device = work?.target_node ?? ""
  const agent = work ? taskAgent(work) : null
  const AgentIcon = agent ? providerIcons[agent] : null
  const progress = workspace.liveProgress.find((item) => item.kind === "native" && item.work_id === workId && item.target_node === device)
  const progressText = progress?.text?.trim() ?? ""
  const stale = Boolean(state && taskStale(state, workspace.connectionOnline))
  const plan = parseSummarySteps(work?.summary ?? "")
  const conciseProgress = plan ? plan.find((step) => step.state === "current")?.text ?? ""
    : work ? taskProgress(work, workspace.liveProgress).trim().split(/\r?\n/).filter((line) => line.trim()).at(-1) ?? "" : ""
  const progressStatus = progress?.status && progress.status !== "awaiting_input" ? progressLabel(progress.status) : ""
  const progressHeadline = taskActive(state) ? conciseProgress || (progressStatus !== "进行中" ? progressStatus : "") : ""
  const navigate = useNavigate()
  const checkResult = async () => {
    await workspace.refresh()
    setRetry((value) => value + 1)
  }
  const canAskCheck = workspace.writable && workspace.connectionOnline && !workspace.incomplete && check?.reason !== "offline"
  // Any entry forwards the stop; an unreachable device gets it when it is back.
  const canStop = work && state !== "awaiting_confirmation" && !work.outcome && !work.stop && ["accepted", "running"].includes(work.state)
  const leave = from === "home" ? { to: "/" as const } : { to: "/b/$botId" as const, params: { botId } }
  const close = () => void navigate(leave)
  const modal = !useSyncExternalStore(followWidth, () => window.matchMedia(WIDE).matches, () => true)
  const titleId = useId()
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => { if (event.key === "Escape" && !event.defaultPrevented) close() }
    window.addEventListener("keydown", onKey)
    return () => window.removeEventListener("keydown", onKey)
  }, [botId, from])
  // The last progress line is stale once a task ends, so it never stands in for a result.
  // A failed task's text is whatever it said before failing, so its cause leads and that text waits in 详细信息.
  // A task settled by hand carries no text either, so an empty result shows no section rather than an odd placeholder.
  const failed = ["failed", "rejected", "dispatch_rejected"].includes(state)
  const cause = work ? workFailure(work) : ""
  const result = failed ? cause || taskFailureFallback : work?.result_text || cause
  // It may have done its writes anyway, so it is checked first; running it again could do them twice.
  const unknown = Boolean(work && (state === "unknown" || state === "unverified" || state === "dispatch_unverified" || outcomeUnknown(work.failure, work.failure_reason)))
  const next = followUp(state ?? "", unknown)
  const taskTarget = work?.target?.kind === 'task' || work?.target?.kind === 'channel_task' ? work.target : null
  const followUpLabel = workFollowUpActionLabel({ unknown, next, hasTaskTarget: Boolean(taskTarget), state: state ?? '' })
  // App Server cannot withdraw one input steered into a turn, so stopping one stops every work sharing it.
  const sharing = work?.turn_id ? workspace.openWorks.filter((item) => item.conversation_id === work.conversation_id && item.work_id !== work.work_id && !item.outcome && item.thread_id === work.thread_id && item.turn_id === work.turn_id) : []
  const stop = canStop ? () => workspace.interruptWork(work.work_id) : null
  const asked = promptSummary(work?.prompt ?? "", work?.title ?? "")
  const coordination = work?.coordination_job
  const canContinue = Boolean(work && !work.outcome && !work.stop && ["accepted", "running"].includes(work.state))
  // A work whose result is unknown may still write; new input waits until the result is checked.
  const inputPaused = !canContinue && (!work?.outcome || unknown || work?.outcome === "unverified")
  const inputIntent = canContinue || inputPaused ? promptIntent(input) : "new_task"

  const recordsNotice = recentRecordsNotice(workspace.connectionOnline, true)
  const elapsed = work ? <Elapsed start={work.dispatched_at_ms} end={work.finished_at_ms} active={taskActive(shown) && !taskStale(shown, workspace.connectionOnline)} /> : null
  const content = <>
    {modal && state ? <div className="flex items-center gap-2 pb-4 text-sm text-secondary"><StatusPill tone={tone(state)}>{taskStale(state, workspace.connectionOnline) ? staleTaskLabel : taskLabel(state)}</StatusPill>{elapsed}</div> : null}
    <header hidden={modal} className="flex min-h-14 shrink-0 items-center gap-2 border-b px-4 py-2">
      {/* Full screen on a phone, so it leaves like a page, from the start of its header. */}
      <RoutedAction variant="ghost" size="md" className="-ms-2 md:hidden" {...leave} aria-label="返回" title="返回"><ChevronLeft aria-hidden="true" /></RoutedAction>
      <ListChecks aria-hidden="true" className="size-5 shrink-0 text-secondary max-md:hidden" />
      <h2 id={titleId} className="line-clamp-2 min-w-0 flex-1 text-lg font-medium [overflow-wrap:anywhere]" title={work?.title}>{work?.title || "任务"}</h2>
      {state ? taskStale(state, workspace.connectionOnline) ? <StatusPill>{staleTaskLabel}</StatusPill> : <StatusPill tone={tone(state)}>{taskLabel(state)}</StatusPill> : null}
      {modal ? null : <span className="shrink-0 text-sm text-secondary">{elapsed}</span>}
      <RoutedAction variant="ghost" size="md" className="max-md:hidden" {...leave} aria-label="关闭" title="关闭"><X aria-hidden="true" /></RoutedAction>
    </header>
    {!work ? <div className="grid gap-3 p-4"><EmptyState icon={ListChecks} title={!bot ? botCopy.notFound : !workspace.connectionOnline ? workCopy.offlineUnknown : readFailure ? '未能读取这个工作' : workCopy.reading} /><InlineError error={readFailure} />{bot ? <Button type="button" variant="secondary" className="justify-self-start" disabled={!workspace.connectionOnline} onClick={() => setRetry((value) => value + 1)}>重新读取</Button> : null}</div> : <div className="grid min-h-0 flex-1 content-start gap-4 overflow-y-auto p-4">
      {bot ? <Link to="/b/$botId" params={{ botId }} className="flex min-h-11 w-fit items-center gap-1.5 rounded-control text-sm font-medium underline-offset-4 hover:underline"><Bot aria-hidden="true" className="size-4" /><span className="sr-only">所属 Bot </span>{bot.name}</Link> : null}
      <div className="grid gap-1"><p className="text-sm text-secondary">{workCopy.historySource}</p><Button type="button" variant="ghost" size="sm" className="justify-self-start" disabled={!workspace.connectionOnline} onClick={() => setRetry((value) => value + 1)}>{workCopy.reread}</Button></div>
      {recordsNotice ? <p role="status" className="text-sm text-warning">{recordsNotice}</p> : null}
      <InlineError error={readFailure} action={{ label: '重新读取', onClick: () => setRetry((value) => value + 1) }} />
      {device || work.cwd || agent ? <p className="flex min-w-0 items-center gap-x-3 text-sm text-secondary">
        {agent && AgentIcon ? <span className="flex shrink-0 items-center gap-1.5"><AgentIcon aria-hidden="true" className="size-4 shrink-0" />{providerNames[agent]}</span> : null}
        {device ? <span className="flex min-w-0 items-center gap-1.5"><Laptop aria-hidden="true" className="size-4 shrink-0" /><span className="sr-only">设备 </span><span className="truncate">{nodeName(device, lookup)}</span></span> : null}
        {work.cwd ? <span className="flex min-w-0 items-center gap-1.5" title={work.cwd}><FolderOpen aria-hidden="true" className="size-4 shrink-0" /><span className="sr-only">{folderLabels.project} </span><span className="truncate">{projectName(work.cwd)}</span></span> : null}
      </p> : null}
      {progressHeadline ? <p className="line-clamp-2 break-words text-sm text-secondary">{stale ? '最近进展：' : ''}{progressHeadline}</p> : null}
      {!check && (failed || unknown || state === "interrupted") ? <TaskAttentionSummary state={state} unknown={unknown} next={followUpLabel} /> : null}
      {check ? <section className="grid gap-3 rounded-panel border border-warning-border bg-warning-subtle p-3">
        <h3 className="flex items-center gap-2 font-medium"><CircleQuestionMark aria-hidden="true" className="size-4 shrink-0 text-warning" />还不知道做完没有</h3>
        <dl className="grid gap-2 text-sm"><div><dt className="font-medium">发生了什么</dt><dd className="text-secondary">{confirmText(check, nodeName(device, lookup))}</dd></div><div><dt className="font-medium">影响</dt><dd className="text-secondary">可能已经做过改动，直接重试可能重复执行。</dd></div><div><dt className="font-medium">下一步</dt><dd className="text-secondary">先查结果，再决定要不要继续。</dd></div></dl>
        {check.reason === "offline" ? <BackOnline device={nodeName(device, lookup)} /> : null}
        <ActionButton variant="primary" className="w-fit justify-self-end" disabled={!canAskCheck || action.busy !== null} action={checkResult}><SearchCheck aria-hidden="true" />先查结果</ActionButton>
        <Details label="我已自行核对">
          <p className="text-sm text-secondary">只记录你的核对结论，不会重新执行任务。</p>
          <div className="flex flex-wrap justify-end gap-2">
            <ActionButton disabled={!workspace.writable} action={settle("interrupted")}>{activityCopy.unfinished}</ActionButton>
            <ActionButton variant="primary" disabled={!workspace.writable} action={settle("completed")}>{activityCopy.finished}</ActionButton>
          </div>
        </Details>
      </section> : null}
      {work.kind === 'task' ? <Details label={workCopy.coordinationRound}>
        {coordination ? <>
          <p>{!workspace.connectionOnline || workspace.nodes.find((node) => node.device_id === device)?.online === false ? workCopy.unknownRecent : schedulerStatus(coordination.state).label}{coordination.lane ? ` · ${agentLaneLabels[coordination.lane]}` : ''}</p>
          {coordination.hold_reason ? <p>{queueHoldLabels[coordination.hold_reason]}</p> : null}
        </> : <p>{workCopy.missingCoordination}</p>}
        <p className="text-sm text-secondary">{workCopy.queueNote}</p>
      </Details> : null}
      {plan ? <Details label={workCopy.planSummary(plan.length)} open={taskActive(state)}><SummarySteps steps={plan} /></Details> : null}
      {taskActive(state) && (progressText || !plan && work.summary) ? <Details label="详细进展"><p className="max-h-[50dvh] overflow-auto whitespace-pre-wrap break-words text-sm">{progressText || work.summary || ""}</p></Details> : null}
      {loaded?.subagents.length ? <Details label={workCopy.claudeSubagents(loaded.subagents.length)}><div className="grid gap-4">{loaded.subagents.map(({ attempt_id, progress }) => <section key={`${attempt_id}:${progress.parent_tool_use_id}`} className="grid gap-1 break-words text-sm">
        <h3 className="font-medium">{taskLabel(progress.status)}</h3>
        <p className="text-secondary">{workCopy.parentCall(progress.parent_tool_use_id, attempt_id)}</p>
        <p>{subagentUsageLabel(progress.usage)}</p>
        {progress.tools.map(tool => <p key={tool.tool_use_id}>{subagentToolLabels[tool.kind]} · {taskLabel(tool.status)}</p>)}
      </section>)}</div></Details> : null}
      {asked.summary ? <section className="grid gap-1"><h3 className="text-sm font-medium text-secondary">{workCopy.askedHeading}</h3><p className="break-words">{asked.summary}</p></section> : null}
      {result && !taskActive(state) && !check ? <section className="grid gap-1"><h3 className="text-sm font-medium text-secondary">{failed || !work.result_text ? "原因" : "结果"}</h3>{!failed && work.result_text ? <Markdown text={result} /> : <p className={`whitespace-pre-wrap break-words ${failed ? "text-danger" : ""}`}>{result}</p>}</section> : null}
      {sharing.length && stop ? <section className="grid gap-1"><h3 className="text-sm font-medium text-secondary">{workCopy.stopTogetherHeading}</h3>
        <ul className="grid gap-1">{sharing.map((item) => <li key={item.work_id} className="flex min-w-0 items-center gap-2"><Link2 aria-hidden="true" className="size-4 shrink-0 text-secondary" /><span className="truncate">{item.title || "任务"}</span></li>)}</ul></section> : null}
      {question || focusQuestion ? <div ref={questionRef} className="scroll-mt-4">{question ? <QuestionCard key={question.question_id} question={question} inTask /> : <p role="status" className="text-sm text-secondary">{!workspace.synced ? questionFocusSyncPending : questionFocusGoneInWork}</p>}</div> : null}
      {stop ? <div className="grid gap-2">
        {confirming || action.busy === "stop" ? <div className="flex flex-wrap items-center gap-2">
          <Button type="button" variant="ghost" disabled={action.busy !== null} onClick={() => setConfirming(false)}>取消</Button>
          <Button type="button" variant="danger" disabled={!workspace.writable || action.busy !== null} onClick={() => void action.run("stop", stop).finally(() => setConfirming(false))}><CircleStop aria-hidden="true" />{action.busy === "stop" ? "正在请求停止…" : "确认停止"}</Button>
          <span className="text-sm text-secondary">停下后不会自动接着做</span>
        </div> : <Button type="button" variant="secondary" className="w-fit" disabled={!workspace.writable || action.busy !== null} onClick={() => setConfirming(true)}><CircleStop aria-hidden="true" />{workStopLabel(sharing.length)}</Button>}
        <InlineError error={action.error} />
      </div> : null}
      {(!check && (failed || unknown || state === "interrupted")) ? <div className="grid gap-2"><div className="flex flex-wrap gap-2">
        {failed && device && fixOnDevice(work) ? <RoutedAction variant="secondary" to="/devices/$deviceId" params={{ deviceId: device }}><Settings aria-hidden="true" />{fixOnDeviceLabel(nodeName(device, lookup))}</RoutedAction> : null}
        {/* After a failure trying again is the next step; a task the person stopped only offers it. */}
        <Button type="button" variant={state === "interrupted" ? "secondary" : "primary"} className="w-fit" disabled={!workspace.writable || action.busy !== null} onClick={() => void action.run("retry", async () => {
          if (unknown) { await checkResult(); return }
          let revision: number | undefined
          if (taskTarget) {
            const state = await workspace.readWorkspaceState({ task_id: taskTarget.task_id })
            const task = state.tasks.find((item) => item.task_id === taskTarget.task_id)
            if (!task) throw new Error(workCopy.queryTaskFirst)
            if (task.action !== 'continue') { await navigate({ to: '/tasks/$taskId', params: { taskId: task.task_id } }); return }
            revision = task.revision
          }
          const request = followUpRequest(next, work)
          await workspace.sendMessage(request, [], undefined, { target: taskTarget ?? { kind: 'work', work_id: work.work_id }, intent: taskTarget ? 'continue' : 'new_task', ...(revision === undefined ? {} : { expected_revision: revision }), conversation_id: work.conversation_id, onSaved: (saved) => { if (!routeActive.current || !workspace.isCurrent()) return; if (saved.target.kind === 'task' || saved.target.kind === 'channel_task') void navigate({ to: '/tasks/$taskId', params: { taskId: saved.target.task_id } }) } })
        })}><BusyIcon busy={action.busy === "retry"} icon={followUpIcons[next]} />{followUpLabel}</Button>
        </div><InlineError error={action.error} />
      </div> : null}
      <Details>
        {asked.folded ? <DetailRow label={workCopy.originalPromptLabel} value={<span className="whitespace-pre-wrap break-words">{work.prompt}</span>} /> : null}
        {failed && work.result_text ? <DetailRow label={workCopy.existingOutput} value={<span className="whitespace-pre-wrap break-words">{work.result_text}</span>} /> : null}
        {work.failure_reason && (check || rawError(work.failure_reason)) ? <DetailRow label={check ? "说明" : workCopy.originalError} value={<span className="break-words">{work.failure_reason}</span>} /> : null}
        {work.cwd ? <DetailRow label="文件夹" value={work.cwd} mono /> : null}
        <CopyDiagnostics label="复制编号" lines={[[workCopy.taskId, work.work_id], ["设备编号", device]]} />
      </Details>
      {workspace.pendingMessages.filter((item) => item.target.kind === 'work' && item.target.work_id === workId).map((item) => <WorkspaceInputStatus key={item.message_id} pending={item} />)}
    </div>}
    {work ? <div className="shrink-0 border-t p-3"><PromptInput value={input} onChange={setInput} files={files} onFiles={setFiles} hint="" reason={inputPaused ? (unknown || work.outcome === "unverified" ? workCopy.checkBeforeContinue : workCopy.cannotSupplement) : workspace.readOnlyNotice || workspace.writeNotice} disabled={!workspace.canSaveMessages || inputPaused} label={workComposerCopy(inputIntent, work.title).label} sendLabel={workComposerCopy(inputIntent, work.title).send} target={<><span className="text-sm text-secondary">{inputIntent === "continue" ? '补充给' : '新任务 · 接着'} · {work.title || '这个工作'}</span><InputQueue target={{ kind: "work", work_id: workId }} /></>} onSubmit={() => {
      const submittedDraft = draft
      if (savingDrafts.current.has(submittedDraft)) return
      savingDrafts.current.add(submittedDraft)
      const text = input, selectedFiles = files
      setSendError(null)
      void workspace.sendMessage(text, selectedFiles, undefined, { target: { kind: 'work', work_id: workId }, intent: inputIntent, conversation_id: work.conversation_id, supersede: true, onSaved: (saved) => { if (!routeActive.current || !workspace.isCurrent() || draftRef.current !== submittedDraft) return; setInput((current) => current === text ? '' : current); setFiles((current) => current === selectedFiles ? [] : current); if (saved.target.kind === 'task' || saved.target.kind === 'channel_task') void navigate({ to: '/tasks/$taskId', params: { taskId: saved.target.task_id } }) } }).then((saved) => { if (saved && draftRef.current === submittedDraft) { setInput((current) => current === text ? '' : current); setFiles((current) => current === selectedFiles ? [] : current) } }).catch(setSendError).finally(() => { savingDrafts.current.delete(submittedDraft) })
    }}><InlineError error={sendError} /></PromptInput></div> : null}
  </>
  return modal ? <Drawer open onOpenChange={open => { if (!open) close() }}><DrawerContent side="right" title={work?.title || "任务"} description="任务详情" className={taskStyles.drawer}>{content}</DrawerContent></Drawer> : <aside ref={holdFocus} tabIndex={-1} aria-label="任务详情" className={taskStyles.aside}>{content}</aside>
}

const followUpIcons: Record<FollowUp, typeof Circle> = { check: SearchCheck, resume: Play, retry: RotateCw }

const steps: Record<SummaryStep["state"], { icon: typeof Circle; className: string; label: string }> = {
  done: { icon: CircleCheck, className: "text-success", label: summaryStepLabels.done },
  current: { icon: CircleDot, className: "text-info", label: summaryStepLabels.current },
  pending: { icon: Circle, className: "text-secondary", label: summaryStepLabels.pending },
}

function SummarySteps({ steps: items }: { steps: SummaryStep[] }) {
  return <ol className="grid gap-1.5">{items.map((item, index) => {
    const step = steps[item.state]
    return <li key={`${item.state}:${index}`} className={cn("flex min-w-0 items-start gap-2", item.state === "pending" && "text-secondary")}><step.icon aria-hidden="true" className={cn("mt-0.5 size-4 shrink-0", step.className)} /><span className="sr-only">{step.label} </span><span className="break-words">{item.text}</span></li>
  })}</ol>
}

function TaskAttentionSummary({ state, unknown, next }: { state: string; unknown: boolean; next: string }) {
  const interrupted = state === "interrupted"
  const Icon = unknown ? CircleQuestionMark : interrupted ? CircleStop : CircleAlert
  const title = unknown ? "结果需要确认" : interrupted ? "任务已中断" : "任务没有完成"
  const happened = unknown ? "设备还没有确认这项任务的结果。" : interrupted ? "这项任务已经停止。" : state === "dispatch_rejected" ? "负责设备没有接下这项任务。" : "这项任务没有成功。"
  const impact = unknown ? "可能已经做过改动，直接重试可能重复执行。" : interrupted ? "停止只影响后续执行，已经产生的内容不会自动撤回。" : "这次任务没有完成，已保存的记录仍会保留。"
  return <section className={cn("grid gap-2 rounded-panel border p-3", unknown || interrupted ? "border-warning-border bg-warning-subtle" : "border-danger-border bg-danger-subtle")}>
    <h3 className="flex items-center gap-2 font-medium"><Icon aria-hidden="true" className={cn("size-4 shrink-0", unknown || interrupted ? "text-warning" : "text-danger")} />{title}</h3>
    <dl className="grid gap-2 text-sm"><div><dt className="font-medium">发生了什么</dt><dd className="text-secondary">{happened}</dd></div><div><dt className="font-medium">影响</dt><dd className="text-secondary">{impact}</dd></div><div><dt className="font-medium">下一步</dt><dd className="text-secondary">{unknown ? "先查结果，再决定要不要继续。" : next}</dd></div></dl>
  </section>
}
