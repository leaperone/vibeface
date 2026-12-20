"use client"

import { BotFace } from "@/components/app/bot-face"
import { ActionCard,BusyIcon,InlineError,claimFocus,toast,useAction,type Tone } from "@/components/arc/product-kit"
import { providerIcons } from "@/features/devices/ai-settings"
import { terms } from "@/lib/glossary"
import { cn } from "@/lib/utils"
import { Link,useNavigate } from "@tanstack/react-router"
import { useDevice } from "@vibeface/client/identity/context.tsx"
import { providerNames } from "@vibeface/client/lib/node.ts"
import { useWorkspace } from "@vibeface/client/workspace/context.tsx"
import { nodeName } from "@vibeface/client/workspace/labels.ts"
import { answerText,approvalNote,approvalTask,attentionLabel,browserTakeoverHint,bulkIgnoreConfirmAfterMs,bulkIgnoreLabels,bulkIgnoreSummary,heldApproval,questionCardCopy,questionMeta,questionParts,settledAnswer,settledLabel,sharedProject } from "@vibeface/client/workspace/questions.ts"
import type { Question,Severity } from "@vibeface/client/workspace/types.ts"
import { Badge } from "@vibeface/uiarc/badge/badge.tsx"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import buttonStyles from "@vibeface/uiarc/button/button.module.css"
import { Textarea } from "@vibeface/uiarc/textarea/textarea.tsx"
import { ChevronRight,CircleAlert,CircleCheck,CircleSlash,CircleX,FolderOpen,Info,Laptop,ListChecks,MessageCircleQuestionMark,RotateCw,SendHorizontal,TriangleAlert,type LucideIcon } from "lucide-react"
import { useRef,useState,type ReactNode } from "react"

const looks: Record<Severity, { icon: LucideIcon; tone: Tone; label?: string }> = {
  urgent: { icon: TriangleAlert, tone: "warning", label: "紧急" },
  attention: { icon: MessageCircleQuestionMark, tone: "warning" },
  info: { icon: Info, tone: "info" },
}

/**
 * A question waiting on the person: a choice sends on tap, the last line takes a written answer, and a new message in the chat sets it aside.
 * `answer`: what the chat already holds for it. `inbox`: also names the bot and links to its chat. `inTask`: inside the task's own panel, which already names the task and device.
 */
export function QuestionCard({ question, answer, inbox = false, inTask = false }: { question: Question; answer?: string; inbox?: boolean; inTask?: boolean }) {
  const workspace = useWorkspace()
  const { directory, ready } = useDevice()
  const action = useAction()
  const navigate = useNavigate()
  const [text, setText] = useState("")
  // Answered here, the result line takes focus after the controls disappear.
  const answering = useRef(false)
  const id = question.question_id
  const inputTarget = question.target
  const taskScope = inputTarget?.kind === 'task' || inputTarget?.kind === 'channel_task' ? inputTarget.task_id : null
  const standing = question.answer?.text ?? answer
  const settled = settledAnswer(standing, workspace.answered[id], question.answer?.author, ready?.principal.device_id)
  const displayAnswer = (value: string) => answerText(question, value)
  // A held approval takes the Node's own actions; 忽略 or the person's own words decline it and stay as the reason.
  const held = heldApproval(question)
  const note = approvalNote(question)
  const { ask, detail } = questionParts(question.text)
  const node = nodeName(question.about.node, { nodes: workspace.nodes, directory })
  // Read back later, an answered approval says which task on which device it settled.
  const heldTask = inTask ? null : approvalTask(question, [...workspace.openWorks, ...(workspace.data?.works ?? [])])
  const about = heldTask ? <span className="flex min-w-0 items-center gap-1"><ListChecks aria-hidden="true" className="size-3.5 shrink-0" /><span className="sr-only">任务 </span><span className="min-w-0 truncate">{heldTask}</span>
    <span aria-hidden="true">·</span><Laptop aria-hidden="true" className="size-3.5 shrink-0" /><span className="sr-only">设备 </span><span className="min-w-0 truncate">{node}</span></span> : null
  if (settled) {
    const { label: settledText, mark } = settledLabel(question, settled.text)
    return <Settled ask={ask} detail={detail} about={about} focus={answering.current} role={standing === undefined || settled.beaten ? "status" : undefined}
      mark={settled.beaten ? <CircleAlert aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-warning" /> : mark === "ignored" ? <CircleSlash aria-hidden="true" className="mt-0.5 size-4 shrink-0" /> : mark === "declined" ? <CircleX aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-danger" /> : <CircleCheck aria-hidden="true" className="mt-0.5 size-4 shrink-0 text-success" />}>
      <span className="text-foreground">{settled.elsewhere ? questionCardCopy.answeredElsewhere(displayAnswer(settled.text)) : settledText}</span>
    </Settled>
  }

  if (question.closed) return <Settled ask={ask} detail={detail} about={about} mark={<CircleSlash aria-hidden="true" className="mt-0.5 size-4 shrink-0" />}>{questionCardCopy.expired}</Settled>

  const pending = workspace.pendingAnswers.find((item) => item.question_id === id)
  const { tone, label, icon: severityIcon } = looks[question.severity]
  const { approval, task, local } = questionMeta(question, workspace.openWorks, workspace.bots, ready?.entry.device_id)
  const icon = approval ? terms.approval.icon : severityIcon
  const disabled = !workspace.writable || action.busy !== null
  const project = question.about.cwd ? sharedProject(question.about.cwd, question.about.node, workspace.nodes) : null
  const send = (key: string, value: string) => {
    if (disabled || pending && value !== pending.text) return
    return action.run(key, async () => {
      answering.current = true
      const result = await workspace.answer(question, value)
      if (result.status === "closed") workspace.announce("这个请求已经不在等待，卡片已关闭。")
      else if (result.status === "already_answered" && result.text !== value.trim()) workspace.announce("这个问题已经回答过了")
      else if (inbox) settledToast(value)
    })
  }
  // Answered in 待处理, the card leaves; the toast leads to the chat the answer went to.
  const settledToast = (value: string) => {
    const bot = question.bot
    const { mark } = settledLabel(question, value)
    toast(mark === "ignored" ? "已忽略" : mark === "declined" && held ? "已拒绝" : "已回答", { tone: "success", action: inputTarget && (taskScope || bot) ? { label: "查看", onClick: () => {
      if (taskScope) void navigate({ to: '/tasks/$taskId', params: { taskId: taskScope } })
      else if (inputTarget?.kind === 'channel_member') void navigate({ to: '/channels/$channelId', params: { channelId: inputTarget.channel_id } })
      else if (bot && inputTarget?.kind === 'work') void navigate({ to: '/b/$botId/work/$workId', params: { botId: bot.bot_id, workId: inputTarget.work_id } })
      else if (bot) void navigate({ to: "/b/$botId", params: { botId: bot.bot_id }, ...(inputTarget?.kind === 'routine' ? { search: { routine: inputTarget.trigger } } : {}) })
    } } : undefined })
  }
  return <ActionCard
    icon={icon}
    tone={tone}
    title={<>{label ? <span className="sr-only">{label}：</span> : null}<span className="[overflow-wrap:anywhere]">{ask}</span></>}
  >
    <p className="text-sm text-secondary">{attentionLabel(question)}{question.attention?.device_id ? ` · 处理设备 ${nodeName(question.attention.device_id, { nodes: workspace.nodes, directory })}` : ''}</p>
    {note ? <p className="text-sm text-secondary">{note}</p> : null}
    {question.attention?.kind === 'browser_takeover' ? <p className="text-sm text-secondary">{browserTakeoverHint}</p> : null}
    <Lines text={detail} />
    {inTask ? null : <p className="flex min-w-0 items-center gap-3 text-sm text-secondary">
      {taskScope ? <Link to="/tasks/$taskId" params={{ taskId: taskScope }} className="inline-flex min-h-11 items-center gap-1 underline underline-offset-4"><ListChecks aria-hidden="true" className="size-4" />{questionCardCopy.openTask}</Link> : null}
      {task ? <Link to="/b/$botId/work/$workId" params={{ botId: task.bot_id, workId: task.work_id }} search={inbox ? { from: "home" } : {}} className="inline-flex min-w-12 items-center gap-1 rounded-control underline-offset-4 hover:text-foreground hover:underline max-md:min-h-11">
        <ListChecks aria-hidden="true" className="size-4 shrink-0" /><span className="sr-only">任务 </span><span className="truncate">{task.title}</span>
      </Link> : null}
      {question.about.agent ? <Meta icon={providerIcons[question.about.agent]} label="来自" compact={Boolean(task)}>{providerNames[question.about.agent]}</Meta> : null}
      {project ? <Meta icon={FolderOpen} label="项目" title={project.path} compact={Boolean(task)}>{project.name}</Meta> : null}
      {/* As on task rows, only another device is named on screen. */}
      {local ? <span className="sr-only">设备 {node}</span>
        : <Meta icon={Laptop} label="设备" title={node} compact={Boolean(task)}>{node}</Meta>}
      {inbox && question.bot && inputTarget && !taskScope ? <Link to="/b/$botId" params={{ botId: question.bot.bot_id }} search={inputTarget?.kind === "routine" ? { routine: inputTarget.trigger } : {}} title={question.bot.name} className="ms-auto inline-flex min-w-0 shrink-[2] items-center justify-end gap-1.5 rounded-control font-medium text-foreground underline-offset-4 hover:underline max-md:min-h-11 max-md:min-w-11">
        <BotFace bot={workspace.bots.find((item) => item.bot_id === question.bot?.bot_id) ?? { bot_id: question.bot.bot_id, avatar: null }} mood="idle" size={16} /><span className="sr-only">去对话 </span><span className="truncate max-sm:sr-only">{question.bot.name}</span><ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
      </Link> : null}
    </p>}
    {pending ? <p role="status" className="flex min-w-0 flex-wrap items-center gap-x-2 text-sm text-secondary">
      <CircleAlert aria-hidden="true" className="size-4 shrink-0 text-warning" />
      <span className="min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere] text-foreground">{displayAnswer(pending.text)}</span>
      <span aria-hidden="true">·</span>{action.busy !== null ? questionCardCopy.sending : questionCardCopy.undelivered}<span aria-hidden="true">·</span>
      <Button type="button" variant="ghost" disabled={disabled} aria-busy={action.busy === "retry" || undefined} onClick={() => void send("retry", pending.text)}><BusyIcon busy={action.busy === "retry"} icon={RotateCw} />{questionCardCopy.retry}</Button>
    </p> : <div className="grid gap-2">
      {/* As in agent tools, a choice's number picks it while one of the choices has focus; the group alone listens, so another card never answers. */}
      {question.choices.length ? <div role="group" aria-label="选一个回答" aria-keyshortcuts={question.choices.slice(0, 9).map((_, index) => String(index + 1)).join(' ')} className="grid min-w-0 gap-2" onKeyDown={(event) => {
        const index = Number(event.key) - 1
        if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey || event.nativeEvent.isComposing || !Number.isInteger(index) || index < 0 || index >= Math.min(9, question.choices.length)) return
        event.preventDefault()
        void send(`choice:${index}`, question.choices[index].label)
      }}>
        {/* Arc's button keeps its label on one centered line, so a choice uses its classes on a plain button to wrap from the start. */}
        {question.choices.map((choice, index) => <button key={index} type="button" className={`${buttonStyles.button} ${buttonStyles.ghost} -mx-2 h-auto items-start! justify-start! whitespace-normal! px-2! py-2! text-start`} disabled={disabled} aria-busy={action.busy === `choice:${index}` || undefined} onClick={() => void send(`choice:${index}`, choice.label)}>
          {/* The one choice that approves a held request reads as the primary action. */}
          <span aria-hidden="true" className={`mt-0.5 flex w-4 shrink-0 justify-center tabular-nums ${choice.action === "allow_once" ? "text-accent-strong" : "text-secondary"}`}>{action.busy === `choice:${index}` ? <BusyIcon busy /> : index + 1}</span>
          <span className="grid min-w-0 flex-1 gap-0.5">
            <span className="flex min-w-0 flex-wrap items-center gap-1.5">
              <span className={`min-w-0 whitespace-pre-wrap [overflow-wrap:anywhere] ${choice.action === "allow_once" ? "font-medium text-accent-strong" : ""}`}>{displayAnswer(choice.label)}</span>
              {choice.recommended ? <Badge size="sm" tone="info">{questionCardCopy.recommended}</Badge> : null}
              {choice.risk === "high" ? <Badge size="sm" tone="danger">{questionCardCopy.highRisk}</Badge> : choice.risk === "medium" ? <Badge size="sm" tone="warning">{questionCardCopy.mediumRisk}</Badge> : null}
            </span>
            {choice.description ? <span className="whitespace-pre-wrap [overflow-wrap:anywhere] text-xs font-normal text-secondary">{choice.description}</span> : null}
          </span>
        </button>)}
      </div> : null}
      <div className="flex min-w-0 items-end gap-2">
        <div className="min-w-0 flex-1"><Textarea label={questionCardCopy.yourAnswer} aria-label={questionCardCopy.yourAnswer} rows={1} placeholder={question.choices.length ? questionCardCopy.orWrite : questionCardCopy.writeAnswer} className="max-h-60 min-h-11! resize-none! [field-sizing:content]" value={text} maxLength={4000} disabled={disabled} onChange={(event) => setText(event.target.value)} /></div>
        <Button type="button" size="md" className="shrink-0" aria-label={questionCardCopy.sendAnswer} disabled={disabled || !text.trim()} aria-busy={action.busy === "answer" || undefined} onClick={() => void send("answer", text)}><BusyIcon busy={action.busy === "answer"} icon={SendHorizontal} /></Button>
      </div>
    </div>}
    <InlineError error={action.error} />
  </ActionCard>
}

function Lines({ text, className }: { text: string; className?: string }) {
  return text ? <p className={cn("whitespace-pre-wrap [overflow-wrap:anywhere] text-base", className)}>{text}</p> : null
}

function Settled({ ask, detail, about, mark, focus = false, role, children }: { ask: string; detail: string; about?: ReactNode; mark: ReactNode; focus?: boolean; role?: "status"; children: ReactNode }) {
  const line = <span role={role} className="grid min-w-0 flex-1 gap-0.5">
    {about}
    <span className="flex min-w-0 flex-col gap-0.5 sm:flex-row sm:gap-2">
      <span className="min-w-0 truncate sm:max-w-[40%] sm:shrink-0" title={ask}>{ask}</span>
      <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{children}</span>
    </span>
  </span>
  const settled = "flex min-h-9 min-w-0 items-start gap-2 px-2 py-2 outline-none"
  if (!detail) return <p ref={focus ? claimFocus : undefined} tabIndex={-1} className={cn("-mx-2 text-sm text-secondary", settled)}>{mark}{line}</p>
  return <details className="group -mx-2 text-sm text-secondary">
    <summary ref={focus ? claimFocus : undefined} className={cn(settled, "cursor-pointer list-none rounded-control hover:text-foreground   [&::-webkit-details-marker]:hidden")}>
      {mark}{line}<ChevronRight aria-hidden="true" className="mt-0.5 size-4 shrink-0 transition-transform duration-200 group-open:rotate-90" />
    </summary>
    <Lines text={detail} className="ps-8 pe-2 pb-2" />
  </details>
}


/** `compact`: on a phone it gives way to the task link, so the line keeps to one row. */
function Meta({ icon: Icon, label, title, compact = false, children }: { icon: LucideIcon; label: string; title?: string; compact?: boolean; children: ReactNode }) {
  return <span className={compact ? "inline-flex min-w-0 items-center gap-1 max-sm:hidden" : "inline-flex min-w-0 items-center gap-1"} title={title}>
    <Icon aria-hidden="true" className="size-4 shrink-0" /><span className="sr-only">{label} </span><span className="truncate">{children}</span>
  </span>
}

/**
 * Ignores every given question. The first press asks and says what it costs; 确认 does it, 取消 or Escape takes it back.
 * The question is asked about the cards shown then: when that set changes, it has to be asked again. While it runs the
 * cards leave the list one by one, so the run keeps the set it started with and stays on screen until it ends.
 */
export function IgnoreQuestions({ questions }: { questions: readonly Question[] }) {
  const workspace = useWorkspace()
  const shown = questions.map((question) => question.question_id).join("\n")
  const [asked, setAsked] = useState<{ shown: string; at: number } | null>(null)
  const [running, setRunning] = useState<readonly Question[] | null>(null)
  if (!questions.length && !running) return null
  const labels = bulkIgnoreLabels(running ?? questions)
  const ask = () => { setAsked({ shown, at: Date.now() }); workspace.announce(`${labels.confirm}？${labels.consequence}`) }
  const ignore = async () => {
    if (!asked || Date.now() - asked.at < bulkIgnoreConfirmAfterMs) return
    setRunning(questions)
    await workspace.run(async () => { workspace.announce(bulkIgnoreSummary(await workspace.ignoreQuestions(questions))) }, "忽略待处理问题")
    setRunning(null)
    setAsked(null)
  }
  if (!running && asked?.shown !== shown) return <Button type="button" variant="ghost" disabled={!workspace.writable} onClick={ask}><CircleSlash aria-hidden="true" />{labels.ask}</Button>
  // Escape is this control's own cancel; an open panel behind it must not close with it.
  return <div className="flex min-w-0 flex-wrap items-center justify-end gap-2" onKeyDown={(event) => { if (event.key === "Escape" && !running) { event.preventDefault(); setAsked(null) } }}>
    <p className="min-w-0 text-sm text-secondary">{labels.consequence}</p>
    <Button type="button" variant="ghost" disabled={running !== null} onClick={() => setAsked(null)}>取消</Button>
    <Button type="button" variant="danger" autoFocus loading={running !== null} onClick={() => void ignore()}><CircleSlash aria-hidden="true" />{labels.confirm}</Button>
  </div>
}
