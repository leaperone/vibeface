import { HistoryControls } from '../chat/history-controls'
import { Elapsed } from "@/features/workspace/elapsed.tsx"
"use client"

import { Details,SettingsGroup,SettingsRow,StatusPill,useAction,type Tone } from "@/components/arc/product-kit"
import { cn } from "@/lib/utils"
import { Link } from "@tanstack/react-router"
import { runtimeLabel, unnamedBot } from "@vibeface/client/chat/protocol.ts"
import { messageOf,providerNames } from "@vibeface/client/lib/node.ts"
import { changeTitle,formatWhen,scheduleFrequency,scheduleNextRunSuffix } from "@vibeface/client/workspace/bot-settings.ts"
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { contextBytesLine,contextCopy,contextCoverageLabels,contextDynamicFingerprintLine,contextGenerationInvalidated,contextIndexLabels,contextStableFingerprintLine,contextStageMissing,contextStages,memoryConflictCountLabel,memoryConflictEpochLine,memoryConflictLabel,memoryConflictRecordLine,memoryConflictRevisionLine,memoryContinueFromCurrent,memoryControlCopy,memoryEntryMetaLine,memoryMissingCopy,memorySavedLabel,memorySourceEventLine,memorySyncConflictCountLabel,memoryVersionLine,nativeSessionObservation,nodeName,openBackgroundWorkLabel,remoteMemoryConflictLabel,schedulerStatus,sessionConfigCarryoverCopy,shownState,taskLabel } from "@vibeface/client/workspace/labels.ts"
import { memoryBase,memoryResultLabel,memorySaved,memorySyncConflictLabel,type MemoryControls } from "@vibeface/client/workspace/memory.ts"
import { answerText,heldApproval } from "@vibeface/client/workspace/questions.ts"
import { steeringSupplementReceiptLine } from '@vibeface/client/workspace/presentation.ts'
import { newId } from "@vibeface/client/workspace/storage.ts"
import type { BotChange,BotRecord,BotSettings,ContextProjection,ConversationPayload,CoordinationCheck,MemoryBase,MemoryControlResult,NodeInfo,Question,WorkRecord } from "@vibeface/client/workspace/types.ts"
import { Button } from "@vibeface/uiarc/button/button.tsx"
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Textarea } from "@vibeface/uiarc/textarea/textarea.tsx"
import { BrainCircuit,ChevronLeft,CircleCheck,CircleDashed,CircleHelp,CircleQuestionMark,CircleX,Cpu,EyeOff,Laptop,ListChecks,MessageCircle,MessagesSquare,ScrollText,Unplug,UserRound,type LucideIcon } from "lucide-react"
import { useLayoutEffect,useRef,useState } from "react"
import { CollaborationPanel } from "./collaboration-panel"
import { ScopeContextDetails,WorkspaceInputStatus } from './workspace-chat'

type ContextPanelProps = {
  bot: Pick<BotRecord, "bot_id" | "name">
  data: ConversationPayload
  nodes: readonly NodeInfo[]
  connected: boolean
  onBack: () => void
  memory: MemoryControls
}


export function ContextPanel({ bot, data, nodes, connected, onBack, memory }: ContextPanelProps) {
  const workspace = useWorkspace()
  const [historyQuery, setHistoryQuery] = useState('')
  const root = useRef<HTMLDivElement>(null)
  useLayoutEffect(() => {
    root.current?.closest<HTMLElement>('[data-slot="sheet-content"]')?.scrollTo({ top: 0, behavior: "auto" })
  }, [])
  const owner = data.conversation?.owner
  const ownerName = nodeName(owner ?? undefined, { nodes })
  const messages = historyQuery.trim() ? data.messages.filter((message) => message.text.toLocaleLowerCase().includes(historyQuery.trim().toLocaleLowerCase())) : data.messages.slice(-4)
  const works = data.works
  const changes = data.changes
  const questions = data.questions
  const checks = data.checks
  return <div ref={root} className="grid gap-5 px-4 pb-[max(1.5rem,env(safe-area-inset-bottom))]">
    <header className="flex min-w-0 items-start gap-2">
      <Button type="button" variant="ghost" size="md" className="-ms-2 shrink-0" aria-label="返回 Bot 设置" title="返回 Bot 设置" onClick={onBack}><ChevronLeft aria-hidden="true" /></Button>
      <div className="min-w-0 flex-1 pt-1">
        <h2 className="text-lg font-medium">上下文和会话</h2>
        <p className="truncate text-sm text-secondary">共享摘要和持久记忆，随当前聊天更新</p>
      </div>
      <StatusPill tone="info" icon={MessagesSquare}>共享事实</StatusPill>
    </header>
    <HistoryControls key={`${workspace.generation}:${workspace.conversationId}`} workspace={workspace} />
    {data.scheduler?.remote?.memory_conflicts?.length ? <Details label={remoteMemoryConflictLabel(data.scheduler.remote.memory_conflicts.length)}>
      <ul className="grid gap-2">{data.scheduler.remote.memory_conflicts.map((conflict) => <li key={conflict.history_id} className="grid gap-1"><p>{memoryConflictLabel(conflict.reason)}</p><p className="break-all text-sm">{memoryConflictRecordLine(conflict)}</p></li>)}</ul>
    </Details> : null}
    <section className="relative overflow-hidden rounded-panel border border-accent/15     p-4 " aria-label="上下文概览">
      <div aria-hidden="true" className="pointer-events-none absolute -end-10 -top-12 size-32 rounded-pill bg-accent/10 blur-2xl" />
      <div className="relative grid gap-4">
        <div className="flex min-w-0 items-center gap-3"><span className="grid size-9 shrink-0 place-items-center rounded-panel bg-accent-subtle text-accent-strong  ring-accent/20"><MessagesSquare aria-hidden="true" className="size-5" /></span><div className="min-w-0"><p className="font-medium">共享上下文</p><p className="text-sm text-secondary">事实、工作和会话各自有边界</p></div></div>
        <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
          <ContextStat label="消息" value={data.messages.length} />
          <ContextStat label="工作" value={works.length} />
          <ContextStat label="问题" value={questions.length} />
          <ContextStat label="检查" value={checks.length} />
        </div>
      </div>
    </section>
    <section className="grid gap-3 rounded-panel border bg-surface p-4" aria-label={contextCopy.roundSources}>
      <h3 className="font-medium">{contextCopy.roundSources}</h3>
      <p className="text-sm text-secondary">{contextCopy.roundScope(bot.name)}</p>
      <p className="text-sm text-secondary">{contextCopy.syncedCiteNote}</p>
      {!connected || data.scheduler?.remote?.reachable === false ? <p role="status" className="text-sm text-warning">{contextCopy.unknownTarget}</p> : null}
      {data.scheduler?.context ? <ScopeContextDetails context={data.scheduler.context} /> : <p className="text-sm text-secondary">{contextCopy.compileMissing}</p>}
      {workspace.pendingMessages.filter((item) => item.target.kind === 'bot_main' && item.target.bot_id === bot.bot_id).map((item) => <div key={item.message_id} className="grid gap-2"><p className="line-clamp-2 text-sm">{item.text}</p><WorkspaceInputStatus pending={item} /></div>)}
      {(data.scheduler?.jobs ?? []).filter((job) => job.receipt).map((job) => <p key={job.trigger} className="break-all text-sm text-secondary">{steeringSupplementReceiptLine({ id: job.message_id ?? job.trigger, actualTurnId: job.receipt?.actual_turn_id })}</p>)}
    </section>
    <Details label="数据来源和边界">
      <ul className="grid gap-2">
        <li><span className="font-medium text-foreground">共享聊天事实：</span>消息、工作、变更和问题来自当前聊天快照。</li>
        <li><span className="font-medium text-foreground">本机调度观察：</span>排队和运行状态只代表这台设备最近一次看到的情况。</li>
        <li><span className="font-medium text-foreground">负责设备：</span>其他设备负责时，运行状态来自它最近返回的观察。</li>
        <li><span className="font-medium text-foreground">编译摘要：</span>只包含版本指纹和覆盖数量，不包含完整提示词或 AI 原生会话。</li>
      </ul>
    </Details>
    <AgentContinuity data={data} nodes={nodes} connected={connected} memory={memory} />

    <SettingsGroup title={contextCopy.botIdentity}>
      <SettingsRow icon={UserRound} label="Bot" description="当前聊天" children={<span className="max-w-44 truncate" title={bot.name}>{bot.name}</span>} />
      {owner ? <SettingsRow icon={Laptop} label={contextCopy.responsibleDevice} description="共享聊天事实" children={<span className="max-w-44 truncate" title={ownerName}>{ownerName}</span>} /> : null}
    </SettingsGroup>

    <SettingsGroup title="共享上下文">
      <div className="grid gap-2 px-4 pt-3 text-sm"><Input label={`${contextCopy.searchLoadedHistory} ${contextCopy.loadedMainMessages(bot.name, data.messages.length)}`} type="search" value={historyQuery} onChange={(event) => setHistoryQuery(event.currentTarget.value)} placeholder={contextCopy.searchPlaceholder} /><span className="text-secondary">{contextCopy.loadedMainMessages(bot.name, data.messages.length)}</span></div>
      <SettingsRow icon={MessageCircle} label="消息摘要" description="共享聊天事实" children={<span>{data.messages.length} 条</span>} />
      {messages.length ? <Details label="查看最近消息">
        <ul className="grid gap-3">
          {messages.map((message) => <li key={message.message_id} className="grid min-w-0 gap-1 rounded-control border bg-surface px-3 py-2">
            <div className="flex min-w-0 items-center gap-2 text-sm">
              <span className="font-medium">{message.sender?.name ?? roleName(message.role)}</span>
              <time className="ms-auto shrink-0 text-secondary tabular-nums" dateTime={new Date(message.created_at_ms).toISOString()}>{formatWhen(message.created_at_ms)}</time>
            </div>
            <p className="line-clamp-3 whitespace-pre-wrap [overflow-wrap:anywhere]">{message.text}</p>
          </li>)}
        </ul>
      </Details> : <p className="px-4 pb-3 text-sm text-secondary">还没有聊天记录</p>}
      <SettingsRow icon={ListChecks} label="工作摘要" description="共享工作投影" children={<span>{works.length} 项</span>} />
      {works.length ? <Details label="查看工作摘要">
        <ul className="grid gap-2">
          {works.map((work) => <WorkSummary key={work.work_id} work={work} botId={bot.bot_id} nodes={nodes} />)}
        </ul>
      </Details> : <p className="px-4 pb-3 text-sm text-secondary">还没有工作</p>}
      <div className="grid gap-2 px-4 py-3">
        <div className="flex flex-wrap items-center gap-2"><StatusPill tone="warning" icon={EyeOff}>完整历史摘要未提供</StatusPill><span className="text-sm text-secondary">不从聊天或本机会话猜测</span></div>
        <Details label="为什么没有完整历史摘要"><p>当前快照只提供本轮上下文的覆盖数量，不返回完整历史或交接内容。已编译不代表已发送，AI 会话缓存也不是聊天记录。</p></Details>
      </div>
    </SettingsGroup>

    <SettingsGroup title={`设置变更 · ${changes.length}`}>
      <SettingsRow icon={ScrollText} label="变更记录" description="共享聊天事实" children={<span>{changes.length} 条</span>} />
      {changes.length ? <Details label="查看变更记录">
        <ul className="grid gap-2">
          {changes.map((record) => <li key={record.change_id} className="grid min-w-0 gap-1 rounded-control border bg-surface px-3 py-2">
            <div className="flex min-w-0 items-center gap-2"><span className="min-w-0 truncate font-medium">{changeTitle([record.change])}</span><time className="ms-auto shrink-0 text-sm text-secondary tabular-nums" dateTime={new Date(record.created_at_ms).toISOString()}>{formatWhen(record.created_at_ms)}</time></div>
            <p className="text-sm text-secondary">{changeFields(record.change)}</p>
          </li>)}
        </ul>
      </Details> : null}
    </SettingsGroup>

    <SettingsGroup title={contextCopy.questionsAndChecks}>
      <SettingsRow icon={CircleHelp} label="问题" description="共享聊天事实" children={<span>{questions.length} 条</span>} />
      {questions.length ? <Details label="查看问题">
        <ul className="grid gap-2">{questions.map((question) => <QuestionSummary key={question.question_id} question={question} />)}</ul>
      </Details> : null}
      <SettingsRow icon={CircleQuestionMark} label="检查" description="本机观察" children={<span>{checks.length} 项</span>} />
      {checks.length ? <Details label="查看检查">
        <ul className="grid gap-2">{checks.map((check) => <CheckSummary key={check.check_id} check={check} />)}</ul>
      </Details> : null}
    </SettingsGroup>

    <section className="grid gap-3" aria-label="协作与队列">
      <h3 className="px-1 text-sm font-medium text-secondary">协作与队列</h3>
      <CollaborationPanel data={data} botId={bot.bot_id} className="gap-4" />
    </section>

    <p className="px-1 text-sm text-secondary">本面板只显示当前快照里的摘要。任务操作仍在任务详情中进行。</p>
  </div>
}

type ContinuityStatus = { tone: Tone; icon: LucideIcon; label: string; detail: string }

function AgentContinuity({ data, nodes, connected, memory }: { data: ConversationPayload; nodes: readonly NodeInfo[]; connected: boolean; memory: MemoryControls }) {
  const scheduler = data.scheduler
  const remote = scheduler?.remote
  const context = scheduler?.context
  const stage = context && contextStages[context.stage]
  const unavailable = !connected || remote?.reachable === false
  const native = unavailable ? null : context?.session_status
  const nativeStatus = nativeSessionObservation(native)
  const openJobs = scheduler?.jobs.filter((job) => schedulerStatus(job.state).group !== "history") ?? []
  const activeJob = openJobs[0]
  const runtime = activeJob?.runtime ?? (scheduler?.jobs ?? []).flatMap((job) => job.runtime ? [job.runtime] : []).sort((left, right) => right.attempted_at_ms - left.attempted_at_ms)[0]
  const status: ContinuityStatus = unavailable
    ? { tone: "warning", icon: Unplug, label: contextCopy.statusUnknown, detail: "连接中断或负责设备不可达，显示最近读取的记录。" }
    : scheduler
      ? { tone: "info", icon: openJobs.length ? Cpu : CircleCheck, label: openJobs.length === 1 ? schedulerStatus(openJobs[0].state).label : openJobs.length ? openBackgroundWorkLabel(openJobs.length) : "状态已读取", detail: runtime ? runtimeLabel(runtime) : "当前快照尚未记录回合配置。" }
      : { tone: "neutral", icon: CircleDashed, label: contextCopy.backgroundWorkUnprovided, detail: "Bot 身份和共享事实仍会保留。" }
  const owner = data.conversation?.owner
  const ownerName = nodeName(owner ?? undefined, { nodes })
  const ownerLabel = remote?.owner
    ? remote.reachable === false ? "负责设备不可达" : `负责设备 · ${nodeName(remote.owner, { nodes })}`
    : owner === data.local_node ? "由本机负责"
      : owner ? `最近已知负责设备 · ${ownerName}`
        : "负责设备未知"
  return <SettingsGroup title="长期 Agent" footer="聊天事实和记忆保存于共享记录。AI 会话只是本机执行缓存。">
    <div className="grid gap-4 p-4">
      <div className="flex min-w-0 items-start gap-3">
        <span className="grid size-9 shrink-0 place-items-center rounded-panel bg-accent-subtle text-accent-strong  ring-accent/20"><BrainCircuit aria-hidden="true" className="size-5" /></span>
        <div className="min-w-0 flex-1">
          <div className="flex min-w-0 flex-wrap items-center gap-2"><h3 className="min-w-0 flex-1 font-medium">持续身份与后台工作</h3><StatusPill tone={status.tone} icon={status.icon}>{status.label}</StatusPill></div>
          <p className="mt-1 text-sm text-secondary">{status.detail}</p>
        </div>
      </div>
      <ol className="grid gap-2 sm:grid-cols-3" aria-label="长期 Agent 的上下文层次">
        <ContinuityLayer step="1" label="共享事实" detail={`${data.messages.length} 条消息 · ${data.works.length} 项工作`} tone="success" status="已保存" />
        <ContinuityLayer step="2" label="外部会话" detail={`${data.sessions.length} 条归属记录`} tone="info" status="外部归属" />
        <ContinuityLayer step="3" label={contextCopy.nativeSession} detail={nativeStatus.detail} tone={native?.resumable && !native.pending_generation ? 'info' : 'warning'} status={nativeStatus.label} />
      </ol>
      <div className="grid gap-2">
        <div className="flex flex-wrap items-center gap-2"><span className="font-medium">{contextCopy.roundHeading}</span><StatusPill tone={unavailable ? 'warning' : stage?.tone ?? 'neutral'}>{unavailable ? contextCopy.statusUnknown : stage?.label ?? '未提供'}</StatusPill></div>
        <p className="text-sm text-secondary">{unavailable ? '下面保留最近读取的编译记录，当前执行和续接状态未知。' : stage?.detail ?? contextStageMissing}</p>
        {context ? <ContextDetails context={context} /> : null}
      </div>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        <ContinuityStat label="持久记忆" value={data.bot_settings.memory.length} />
        <ContinuityStat label="定时任务" value={data.bot_settings.schedules.length} />
        <ContinuityStat label="外部归属" value={data.sessions.length} />
        <ContinuityStat label={contextCopy.backgroundWork} value={scheduler?.jobs.length ?? null} />
      </div>
      <MemorySummary key={memory?.conversationId} settings={data.bot_settings} context={context} memory={memory} />
      {data.bot_settings.schedules.length ? <Details label={`查看定时任务 · ${data.bot_settings.schedules.length}`}>
        <ul className="grid gap-2">{data.bot_settings.schedules.map((schedule) => <li key={schedule.schedule_id} className={cn("grid gap-1 rounded-control border bg-surface px-3 py-2", !schedule.enabled && "text-secondary")}>
          <div className="flex min-w-0 items-center gap-2"><span className="min-w-0 flex-1 truncate font-medium" title={schedule.name}>{schedule.name}</span><StatusPill tone={schedule.enabled ? "info" : "neutral"}>{schedule.enabled ? "启用" : "已暂停"}</StatusPill></div>
          <p className="line-clamp-2 whitespace-pre-wrap text-sm text-secondary">{schedule.prompt}</p>
          <p className="text-sm text-secondary">{scheduleFrequency(schedule)}{scheduleNextRunSuffix(schedule.next_run_at_ms)}</p>
        </li>)}</ul>
      </Details> : <p className="text-sm text-secondary">暂无待执行定时任务</p>}
      <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-control bg-surface-muted/45 px-3 py-2 text-sm">
        <span className="font-medium">{ownerLabel}</span>
        {remote?.reachable === false ? <StatusPill tone="warning" icon={Unplug}>状态未知</StatusPill> : owner ? <StatusPill tone="info">归属已知</StatusPill> : <StatusPill tone="neutral">等待归属</StatusPill>}
      </div>
      <Details label="为什么要把三层分开">
        <p>消息、工作、设置变更和问题是共享事实。外部会话归属记录说明 Bot 关注了哪个外部会话。Bot 的本机缓存能否续接由负责设备报告，结果未知时需要先核对，不能重发操作。</p>
      </Details>
    </div>
  </SettingsGroup>
}

function ContextDetails({ context }: { context: ContextProjection }) {
  return <Details label={contextCopy.roundDetails}>
    <p>会话代次 {context.session_generation} · {contextStages[context.stage].label} · {providerLabel(context.provider)}</p>
    {context.invalidation_reason ? <p>{contextGenerationInvalidated(context.invalidation_reason)}</p> : null}
    <p>{sessionConfigCarryoverCopy(Boolean(context.session_status?.pending_generation))}</p>
    <p>以下为本轮编译时因预算省略的数量。省略内容仍保存在共享记录，可按需读取。</p>
    <ul className="grid grid-cols-2 gap-x-3 gap-y-1">{Object.entries(context.coverage).map(([key, count]) => typeof count === 'number' ? <li key={key}>{contextCoverageLabels[key] ?? contextCopy.otherContent} · {count}</li> : null)}{Object.entries(context.coverage.bot_indexes_omitted).map(([key, count]) => <li key={`index:${key}`}>{contextIndexLabels[key] ?? contextCopy.otherIndex} · {count}</li>)}</ul>
    <p className="text-sm">{contextBytesLine(context.stable_bytes, context.dynamic_bytes)}</p>
    <p className="break-all font-mono text-sm">{contextStableFingerprintLine(context.stable_fingerprint)}</p>
    <p className="break-all font-mono text-sm">{contextDynamicFingerprintLine(context.dynamic_fingerprint)}</p>
  </Details>
}

export function MemorySummary({ settings, context, memory }: { settings: BotSettings; context?: ContextProjection | null; memory: MemoryControls }) {
  const [draft, setDraft] = useState<{ memory_id: string; base: MemoryBase; text: string; result: MemoryControlResult | null } | null>(null)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [notice, setNotice] = useState("")
  const { busy, run, error, clear } = useAction()
  const start = (entry?: BotSettings['memory'][number]) => {
    clear(); setNotice(""); setConfirmDelete(false)
    setDraft({ memory_id: entry?.memory_id ?? newId(), base: memoryBase(entry?.metadata ?? null), text: entry?.text ?? "", result: null })
  }
  const save = (after: string | null) => {
    if (!draft) return
    void run("memory", async () => {
      const result = await memory.controlMemory(memory.conversationId, draft.memory_id, draft.base, after)
      setNotice(memoryResultLabel(result))
      if (memorySaved(result)) { setDraft(null); setConfirmDelete(false) }
      else setDraft({ ...draft, result })
    })
  }
  return <div className="grid gap-3">
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
      <ContinuityStat label="已保存记忆" value={settings.memory.length} />
      <ContinuityStat label="待提交" value={settings.memory_staged_count ?? null} />
      <ContinuityStat label="提交冲突" value={settings.memory_conflicts?.length ?? null} />
      <ContinuityStat label="本轮省略" value={context?.coverage.memory_omitted ?? null} />
    </div>
    <p className="text-sm text-secondary">{memoryControlCopy.ownerObservation}</p>
    <Button type="button" variant="secondary" className="justify-self-start" disabled={!memory?.writable || busy !== null || draft !== null} onClick={() => start()}>{memoryControlCopy.add}</Button>
    {draft ? <div className="grid gap-3 rounded-panel border p-3">
      <div className="grid gap-2"><Textarea label={memoryControlCopy.field} aria-label={memoryControlCopy.field} rows={3} value={draft.text} disabled={busy !== null} onChange={(event) => setDraft({ ...draft, text: event.target.value })} /></div>
      <p className="text-sm text-secondary">{memoryControlCopy.editLimit}</p>
      {draft.result && !memorySaved(draft.result) ? <div className="grid gap-2 text-sm" role="status"><p>{draft.result.current?.text ?? memoryMissingCopy}</p><Button type="button" variant="secondary" className="justify-self-start" disabled={busy !== null} onClick={() => { setDraft({ ...draft, base: memoryBase(draft.result?.current?.metadata ?? null), result: null }); setConfirmDelete(false); clear(); setNotice("") }}>{memoryContinueFromCurrent}</Button></div> : null}
      <div className="flex flex-wrap gap-2">
        <Button type="button" disabled={!memory?.writable || busy !== null || !draft.text.trim()} onClick={() => save(draft.text)}>{busy ? memoryControlCopy.resolving : memoryControlCopy.save}</Button>
        {draft.base.version !== null ? <Button type="button" variant="secondary" disabled={!memory?.writable || busy !== null} onClick={() => setConfirmDelete(true)}>{memoryControlCopy.delete}</Button> : null}
        <Button type="button" variant="ghost" disabled={busy !== null} onClick={() => { setDraft(null); setConfirmDelete(false); clear() }}>{memoryControlCopy.cancel}</Button>
      </div>
      {confirmDelete ? <div className="flex flex-wrap items-center gap-2"><p className="text-sm">{memoryControlCopy.deleteWarning}</p><Button type="button" variant="danger" disabled={!memory?.writable || busy !== null} onClick={() => save(null)}>{memoryControlCopy.confirmDelete}</Button><Button type="button" variant="ghost" disabled={busy !== null} onClick={() => setConfirmDelete(false)}>{memoryControlCopy.keep}</Button></div> : null}
    </div> : null}
    {error ? <p role="alert" className="text-sm text-danger">{messageOf(error)} {memoryControlCopy.draftKept}</p> : null}
    {notice ? <p role="status" className="text-sm">{notice}</p> : null}
    {settings.memory.length ? <Details label={memorySavedLabel(settings.memory.length)}>
      <ul className="grid gap-2">{settings.memory.map((entry) => <li key={entry.memory_id} className="grid gap-2 rounded-control border bg-surface px-3 py-2">
        <p className="whitespace-pre-wrap [overflow-wrap:anywhere]">{entry.text}</p>
        <p className="text-sm text-secondary">{memoryEntryMetaLine(entry.metadata)}</p>
        <Details label={memoryControlCopy.versionLabel}><p className="break-all font-mono text-sm">{memoryVersionLine(entry.metadata)}</p><p className="break-all font-mono text-sm">{memorySourceEventLine(entry.metadata.source_event_hash)}</p></Details>
        <Button type="button" variant="secondary" className="justify-self-start" disabled={!memory?.writable || busy !== null || draft !== null} onClick={() => start(entry)}>{entry.metadata.user_controlled ? memoryControlCopy.edit : memoryControlCopy.takeOver}</Button>
      </li>)}</ul>
    </Details> : <p className="text-sm text-secondary">暂无已保存记忆</p>}
    {settings.memory_conflicts?.length ? <Details label={memoryConflictCountLabel(settings.memory_conflicts.length)}>
      <ul className="grid gap-2">{settings.memory_conflicts.map((conflict) => <li key={conflict.history_id} className="grid gap-1"><p>{memoryConflictLabel(conflict.reason)}</p><p className="break-all font-mono text-sm">{memoryConflictEpochLine(conflict)}</p><p className="break-all font-mono text-sm">{memoryConflictRevisionLine(conflict)}</p></li>)}</ul>
    </Details> : null}
    <Details label={memorySyncConflictCountLabel(settings.memory_sync_conflicts.items.length, settings.memory_sync_conflicts.has_more)}>
      <p className="text-sm text-secondary">{memoryControlCopy.syncConflictNote}</p>
      {settings.memory_sync_conflicts.items.length ? <ul className="grid gap-2">{settings.memory_sync_conflicts.items.map((conflict) => <li key={`${conflict.memory_id}:${conflict.losing_revision}`} className="grid gap-1"><p>{memorySyncConflictLabel(conflict.reason)}</p><p className="break-all font-mono text-sm">记忆 {conflict.memory_id}</p><p className="break-all font-mono text-sm">当前 {conflict.winning_revision} · 其他分支 {conflict.losing_revision}</p></li>)}</ul> : <p className="text-sm text-secondary">{memoryControlCopy.noSyncConflicts}</p>}
      {settings.memory_sync_conflicts.has_more ? <p className="text-sm text-secondary">{memoryControlCopy.syncConflictCap}</p> : null}
    </Details>
  </div>
}

function providerLabel(provider: string) {
  return (providerNames as Record<string, string>)[provider] ?? provider
}

function ContinuityLayer({ step, label, detail, tone, status }: { step: string; label: string; detail: string; tone: Tone; status: string }) {
  return <li className="grid min-w-0 gap-1 rounded-panel border border-border/70 bg-background/55 p-3">
    <div className="flex min-w-0 items-center gap-2"><span aria-hidden="true" className="grid size-5 shrink-0 place-items-center rounded-pill bg-surface-muted text-sm font-medium tabular-nums">{step}</span><span className="min-w-0 truncate font-medium">{label}</span><StatusPill tone={tone}>{status}</StatusPill></div>
    <p className="ps-7 text-sm text-secondary">{detail}</p>
  </li>
}

function ContinuityStat({ label, value }: { label: string; value: number | null }) {
  return <div className="grid gap-0.5 rounded-panel border border-border/70 bg-background/55 px-3 py-2"><span className="text-sm text-secondary">{label}</span><span className="text-lg font-medium tabular-nums">{value ?? "未提供"}</span></div>
}

function ContextStat({ label, value }: { label: string; value: number }) {
  return <div className="grid gap-0.5 rounded-panel border border-border/70 bg-background/55 px-3 py-2"><span className="text-sm text-secondary">{label}</span><span className="text-lg font-medium tabular-nums">{value}</span></div>
}

function roleName(role: string) {
  if (role === "user") return "你"
  if (role === "bot") return unnamedBot
  return "Bot"
}

function WorkSummary({ work, botId, nodes }: { work: WorkRecord; botId: string; nodes: readonly NodeInfo[] }) {
  const state = shownState(work, [...nodes])
  return <li className="min-w-0 rounded-control border bg-surface px-3 py-2">
    <Link to="/b/$botId/work/$workId" params={{ botId, workId: work.work_id }} className="flex min-w-0 items-start gap-2 rounded-control outline-none  ">
      <StatusPill tone={workTone(state)} icon={workIcon(state)}>{taskLabel(state)}</StatusPill>
      <span className="min-w-0 flex-1"><span className="block truncate font-medium" title={work.title}>{work.title || "未命名工作"}</span>{work.summary ? <span className="block line-clamp-2 text-sm text-secondary [overflow-wrap:anywhere]">{work.summary}</span> : null}<span className="block text-sm text-secondary"><Elapsed start={work.dispatched_at_ms} end={work.finished_at_ms} active={false} /></span></span>
    </Link>
  </li>
}

function workTone(state: string): Tone {
  if (["completed", "finished"].includes(state)) return "success"
  if (["failed", "rejected"].includes(state)) return "danger"
  if (["unverified", "awaiting_confirmation", "dispatch_unverified", "unknown"].includes(state)) return "warning"
  return "info"
}

function workIcon(state: string): LucideIcon {
  if (["completed", "finished"].includes(state)) return CircleCheck
  if (["failed", "rejected"].includes(state)) return CircleX
  if (["unverified", "awaiting_confirmation", "dispatch_unverified", "unknown"].includes(state)) return CircleQuestionMark
  return ListChecks
}

function changeFields(change: BotChange): string {
  if (change.kind === "profile") return Object.keys(change).filter((field) => field !== "kind").map((field) => profileField(field)).join("、") || "资料变化"
  if (change.kind === "skill") return `Skill · ${change.after?.name ?? change.before?.name ?? "已移除"}`
  if (change.kind === "schedule") return `定时任务 · ${change.after?.name ?? change.before?.name ?? "已移除"}`
  return `笔记 · ${change.after ?? change.before ?? "已移除"}`
}

function profileField(field: string) {
  return ({ name: "名称", instructions: "说明", model: "模型", skills: "Skill", avatar: "长相" } as Record<string, string>)[field] ?? field
}

function QuestionSummary({ question }: { question: Question }) {
  const answer = question.answer ? answerText(question, question.answer.text) : undefined
  // A held approval's 忽略 or own words decline it, as its own 拒绝 does.
  const refused = question.answer ? heldApproval(question) && answerText(question, question.answer.text) !== "允许本次" : false
  const settled = question.answer ? refused ? '已拒绝' : "已回答" : question.closed ? "已失效" : contextCopy.waitingAnswer
  return <li className="grid min-w-0 gap-1 rounded-control border bg-surface px-3 py-2">
    <div className="flex min-w-0 items-center gap-2"><StatusPill tone={question.answer ? refused ? 'danger' : "success" : question.closed ? "neutral" : "warning"} icon={question.answer ? refused ? CircleX : CircleCheck : question.closed ? CircleX : CircleHelp}>{settled}</StatusPill><span className="min-w-0 truncate font-medium" title={question.text}>{question.text}</span></div>
    {question.answer ? <p className="line-clamp-2 text-sm text-secondary [overflow-wrap:anywhere]">{answer}</p> : null}
  </li>
}

function CheckSummary({ check }: { check: CoordinationCheck }) {
  return <li className="grid min-w-0 gap-1 rounded-control border bg-surface px-3 py-2">
    <div className="flex min-w-0 items-center gap-2"><StatusPill tone="warning" icon={CircleQuestionMark}>需要查看</StatusPill><span className="min-w-0 truncate font-medium" title={check.trigger}>{check.trigger}</span></div>
    {check.detail ? <p className="line-clamp-2 text-sm text-secondary [overflow-wrap:anywhere]">{check.detail}</p> : null}
  </li>
}
