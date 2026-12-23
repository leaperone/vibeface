import { Card } from '@/components/arc/surface'
import { Elapsed } from './elapsed'
import { Link } from 'expo-router'
import { AlarmClock, ArrowDown, ArrowRight, ArrowRightLeft, ArrowUp, BookOpen, Bot, ChevronRight, CircleCheck, CircleQuestionMark, CircleStop, CircleX, Cpu, Hand, Hourglass, Laptop, Link2, LoaderCircle, MessageCircleQuestionMark, NotebookPen, Repeat, ScrollText, Smile, TriangleAlert, Undo2, Unplug, WifiOff, type LucideIcon } from 'lucide-react-native'
import { useMemo, useRef, useState, type ReactNode } from 'react'
import { Pressable, View } from 'react-native'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { failureText, taskError, workFailure, type FailureKind } from '@vibeface/client/lib/errors.ts'
import { replyUnsettled, runtimeLabel, sameTarget } from '@vibeface/client/chat/protocol.ts'
import { activeHandoffs, emptyHandoffs, handoffsEqual, type HandoffSummary } from '@vibeface/client/chat/presence.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { requestRuns, runOutcome, taskOpen } from '@vibeface/client/chat/runs.ts'
import { unrepliedFailures } from '@vibeface/client/chat/timeline.ts'
import { messageOf, providerNames, type ProviderId } from '@vibeface/client/lib/node.ts'
import { changeCopy, changeTitle, firedAt, formatWhen, lineDiff, overwriteCopy, placeChanges, restoreRequest, scheduleFrequency } from '@vibeface/client/workspace/bot-settings.ts'
import { activityCopy, attachmentCountLabel, chatTaskState, confirmText, conversationCopy, interruptedCopy, nodeName, ownerAwayTitle, staleTaskLabel, taskActive, taskAgent, taskCopy, taskLabel, taskProgress, taskStale } from '@vibeface/client/workspace/labels.ts'
import { pendingChecks, type WorkCheck } from '@vibeface/client/workspace/model.ts'
import { assertDeferredInputControllable, inputReceiptLocksDeferredControl, taskNeedsPerson } from '@vibeface/client/workspace/presentation.ts'
import { awaitsAnswer, foldAnswers, questionOpen, questionParts, workApproval } from '@vibeface/client/workspace/questions.ts'
import { avatarChangeWords } from '@vibeface/client/avatar/pick.ts'
import type { AvatarEdit, BotChange, BotChangeRecord, InputControlAction, ManagerJob, Overwritten, PendingCheck, QueuedInput, ScheduleView, SkillSet, WorkRecord } from '@vibeface/client/workspace/types.ts'
import { BotFace } from '@/components/bot-face'
import { ActionButton, ErrorText } from '@/components/action'
import { Button } from '@/components/arc/button'
import { ActionCard, providerIcons } from '@/components/kit'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Textarea } from '@/components/arc/textarea'
import { Text } from '@/components/arc/text'
import { useLive } from '@/data/live'
import { touchRow } from '@/lib/layout'
import { cn } from '@/lib/utils'
import { InputStatus } from '@/features/workspace/workspace'
import { QuestionCard } from './question-card'

export type Row = { key: string; node: ReactNode }

/** Why a reply or task failed: its kind's words, else the first line of its original text. */
const cause = (kind: FailureKind | undefined, raw: string | null | undefined) => failureText(kind) || (raw ? taskError(raw).split('\n').at(-1) ?? '' : '')

type Live = NonNullable<ReturnType<typeof useLive>>
type Data = NonNullable<Live['data']>
type Summary = { failures: ReadonlyMap<string, Row[]>; attention: number; handoffs: HandoffSummary }
const quiet: Summary = { failures: new Map(), attention: 0, handoffs: emptyHandoffs }

/** Each work in the state the chat shows. */
function shownTasks(shared: Pick<Live, 'nodes' | 'connectionOnline'>, data: Data) {
  const asking = new Set(data.questions.filter((question) => questionOpen(question) && question.about.request_id).map((question) => question.about.session_id))
  return data.works.map((work) => {
    const state = chatTaskState(work, data.works, shared.nodes)
    const shownAs = state === 'running' && work.thread_id && asking.has(work.thread_id) ? 'waiting' : state
    const away = shownAs === 'dispatch_waiting' && shared.nodes.some((node) => node.device_id === work.target_node && !node.online)
    return { work, state: shownAs, stale: taskStale(shownAs, shared.connectionOnline), away }
  })
}

/** What needs the person, in the order the activity page lists it, and the inputs still on their way. */
function needsPerson(shared: Pick<Live, 'nodes' | 'pendingMessages' | 'workspaceState'>, data: Data, conversationId: string) {
  const owner = data.conversation?.owner
  const here = shared.nodes.find((node) => node.device_id === data.local_node)
  const inputs = shared.pendingMessages.filter((item) => item.conversation_id === conversationId && item.target.kind === 'bot_main')
  const lost = (pending: (typeof inputs)[number]) => Boolean(pending.rejected || pending.delivery === 'unknown' || pending.receipt?.stage === 'unknown')
  return {
    ownerAway: owner && here?.online && here.capabilities?.manager && owner !== here.device_id && !shared.nodes.some((node) => node.device_id === owner && node.online && !node.revoked) ? { owner, here: here.device_id } : null,
    reconciling: (data.scheduler?.jobs ?? []).filter((job) => job.state === 'reconciling' || job.pending_check),
    checks: pendingChecks(data, shared.nodes, conversationId),
    lost: inputs.filter(lost),
    sending: inputs.filter((pending) => !lost(pending)),
    deferred: (shared.workspaceState?.inputs ?? []).filter((input) => input.conversation_id === conversationId && input.deferred && !input.cancelled).sort((left, right) => left.effective_order - right.effective_order),
  }
}

/**
 * What the chat knows besides messages: failure lines, active read-only handoff rows shown inline,
 * and the attention count for the header badge.
 */
export function useChatSummary(conversationId: string): Summary {
  const shared = useLive()
  const { directory } = useDevice()
  const data = shared && shared.conversationId === conversationId ? shared.data : null
  const nodes = shared?.nodes, pendingMessages = shared?.pendingMessages, workspaceState = shared?.workspaceState
  const liveProgress = shared?.liveProgress, connectionOnline = shared?.connectionOnline ?? false
  const botId = shared?.bots.find((bot) => bot.conversation_id === conversationId)?.bot_id
  const askingWorkIds = useMemo(() => {
    if (!data || !shared || !nodes) return new Set<string>()
    return new Set(
      data.works
        .filter((work) => chatTaskState(work, data.works, nodes) === 'running' && Boolean(workApproval({ work, conversationId, questions: data.questions, answered: shared.answered })))
        .map((work) => work.work_id),
    )
  }, [data, nodes, shared?.answered, conversationId])
  const lastHandoffs = useRef<HandoffSummary>(emptyHandoffs)
  // Always evaluate against Date.now() so a stopped clock never feeds a stale timestamp to a newly arrived work.
  const computed = !data || !nodes || !liveProgress
    ? emptyHandoffs
    : activeHandoffs({
        works: data.works, nodes, progress: liveProgress, online: connectionOnline && shared?.dataOrigin !== 'cache', askingWorkIds,
        deviceName: (id) => nodeName(id, { nodes, directory }), now: Date.now(),
      })
  useNow(5000, computed.needsClock)
  if (!handoffsEqual(lastHandoffs.current, computed)) lastHandoffs.current = computed
  const handoffs = lastHandoffs.current
  return useMemo(() => {
    if (!data || !nodes || !pendingMessages) return quiet
    const jobs = data.scheduler?.jobs ?? []
    const failures = new Map([...unrepliedFailures(jobs, data.messages)].map(([at, failed]) => [at, failed.map((job): Row => ({ key: `job:${job.trigger}`, node: <JobLine job={job} /> }))]))
    const need = needsPerson({ nodes, pendingMessages, workspaceState: workspaceState ?? null }, data, conversationId)
    // A task conversation waiting on the person also waits in 待处理, so it marks 动态 as well.
    const tasks = (workspaceState?.tasks ?? []).filter((task) => task.owner_bot === botId && taskNeedsPerson(task)).length
    return {
      failures,
      handoffs,
      attention: (need.ownerAway ? 1 : 0) + need.reconciling.length + need.checks.length + need.lost.length + need.deferred.length + tasks,
    }
  }, [data, nodes, pendingMessages, workspaceState, handoffs, conversationId, botId])
}

/**
 * The activity page: what needs the person, inputs on their way, then tasks, changes and runtimes. Every list is newest first.
 * `tasks`: those no request of the person started; `runs`: each request with the tasks it started and the questions they asked.
 */
export function useChatActivity(conversationId: string, botId: string) {
  const shared = useLive()
  const { directory } = useDevice()
  const data = shared && shared.conversationId === conversationId ? shared.data : null
  if (!shared || !data) return null
  const lookup = { nodes: shared.nodes, directory }
  const jobs = data.scheduler?.jobs ?? []
  const need = needsPerson(shared, data, conversationId)
  const turns = new Map<string, string | undefined>()
  const shown = shownTasks(shared, data)
  const byId = new Map(shown.map((task) => [task.work.work_id, task]))
  const tasks = shown.map(({ work, state, stale, away }): Row => {
    const turn = JSON.stringify([work.thread_id, work.turn_id])
    const joined = work.turn_id ? turns.get(turn) : undefined
    if (work.turn_id && !turns.has(turn)) turns.set(turn, work.title)
    return { key: `task:${work.work_id}`, node: <TaskCard work={work} state={state} stale={stale} away={away} joined={joined} botId={botId} device={nodeName(work.target_node, lookup)} agent={taskAgent(work)} progress={taskProgress(work, shared.liveProgress)} /> }
  })
  const rowOf = new Map(tasks.map((row) => [row.key, row]))
  // Messages to other bots stay on the context page, so a run here holds tasks and questions only.
  // As on the web, a run spins only while one of its tasks spins as its card shows it, never for an offline device or a stale state.
  const grouped = requestRuns({ messages: data.messages, works: data.works, sent: [], questions: data.questions, jobs, underWay: (work) => {
    const task = byId.get(work.work_id)
    return Boolean(task && taskActive(task.state) && !task.stale && !task.away)
  } })
  const answers = foldAnswers(data.messages, data.questions).answers
  const inRun = new Set(grouped.runs.flatMap((run) => run.works.map((work) => `task:${work.work_id}`)))
  const changes = placeChanges(data.messages, data.changes)
  const schedules = data.bot_settings.schedules
  const { ownerAway } = need
  return {
    todo: [
      ...ownerAway ? [{ key: 'owner', node: <ActionCard icon={WifiOff} title={ownerAwayTitle(nodeName(ownerAway.owner, lookup))}
        actions={<ActionButton icon={ArrowRightLeft} disabled={!shared.writable} action={() => shared.takeOver()}>换到 {nodeName(ownerAway.here, lookup)}</ActionButton>} /> }] : [],
      ...need.reconciling.map((job): Row => ({ key: `reconcile:${job.trigger}`, node: <ActionCard icon={CircleQuestionMark} title={activityCopy.reconcilingTitle} actions={<ActionButton action={() => shared.refresh()}>{activityCopy.refresh}</ActionButton>} /> })),
      ...need.checks.map((check): Row => ({ key: check.check_id, node: <ConfirmCard check={check} /> })),
      ...need.deferred.length ? [{ key: 'deferred', node: <DeferredQueue inputs={need.deferred} /> }] : [],
      ...need.lost.map((pending): Row => ({ key: `delivery:${pending.message_id}`, node: <InputStatus pending={pending} /> })),
    ],
    sending: need.sending.map((pending): Row => ({ key: `delivery:${pending.message_id}`, node: <InputStatus pending={pending} /> })),
    runs: grouped.runs.map((run) => {
      const states = run.works.flatMap((work) => byId.get(work.work_id) ?? [])
      const active = run.active && shared.connectionOnline
      const waiting = (question: (typeof run.questions)[number]) => awaitsAnswer(question, shared.answered, answers)
      const ended = !active && !run.questions.some(waiting) && states.every((task) => !task.stale && !taskOpen(task.state))
      return { key: run.message_id, text: run.text, files: run.files, active, ended, result: ended && states.length ? runOutcome(states.map((task) => task.state)) : null, rows: [
        ...run.works.flatMap((work) => rowOf.get(`task:${work.work_id}`) ?? []),
        // A question still waiting is answered in the chat, so here it is one line leading there; a settled one shows its result.
        ...run.questions.map((question): Row => ({ key: `question:${question.question_id}`, node: waiting(question) ? <AskingLine question={question} botId={botId} /> : <QuestionCard question={question} answer={answers.get(question.question_id)} inTask /> })),
      ] }
    }),
    tasks: tasks.filter((row) => !inRun.has(row.key)).reverse(),
    changes: [...changes.first, ...[...changes.after.values()].flat()].map((records): Row => ({ key: `change:${records[0].change_id}`, node: <ChangeCard records={records} schedules={schedules} overwritten={data.overwritten} /> })).reverse(),
    runtime: jobs.flatMap((job): Row[] => job.runtime ? [{ key: `runtime:${job.trigger}`, node: <Text className="text-sm text-muted">{runtimeLabel(job.runtime)}</Text> }] : []).reverse(),
  }
}

/**
 * As the web's queue: release, edit, cancel or reorder within its lane. One write at a time across the whole queue, since each
 * carries its input's control event; an input whose delivery is in flight or unknown stays locked. An edit keeps the attachments.
 */
function DeferredQueue({ inputs }: { inputs: QueuedInput[] }) {
  const shared = useLive()
  const [busy, setBusy] = useState<string | null>(null)
  const [error, setError] = useState('')
  const [editing, setEditing] = useState<{ id: string; text: string } | null>(null)
  const running = useRef(false)
  const control = async (item: QueuedInput, action: InputControlAction, label: string) => {
    if (running.current || !shared?.writable) return
    running.current = true
    setBusy(`${item.input.message_id}:${label}`)
    setError('')
    try {
      const receipt = await shared.queryInput({ message_id: item.input.message_id, target: item.input.target, conversation_id: item.conversation_id })
      assertDeferredInputControllable(receipt)
      await shared.controlInput({ message_id: item.input.message_id, expected_event: item.control_event, action })
      await shared.readWorkspaceState()
      if (action.kind === 'edit') setEditing(null)
    } catch (caught) { setError(messageOf(caught)) } finally { running.current = false; setBusy(null) }
  }
  const lockedFor = (item: QueuedInput) => {
    const pending = shared?.pendingMessages.find((value) => value.message_id === item.input.message_id)
    return busy !== null || !shared?.writable || inputReceiptLocksDeferredControl(pending?.receipt?.stage)
  }
  const button = (item: QueuedInput, action: InputControlAction, label: string, options: { icon?: LucideIcon; variant?: 'secondary' | 'ghost'; disabled?: boolean } = {}) => {
    const mine = busy === `${item.input.message_id}:${label}`
    return <Button key={label} variant={options.variant ?? 'ghost'} disabled={lockedFor(item) || options.disabled} onPress={() => void control(item, action, label)}>
      {mine ? <Icon as={LoaderCircle} /> : options.icon ? <Icon as={options.icon} /> : null}<Text>{label}</Text>
    </Button>
  }
  return <View className="gap-3">
    {inputs.map((item) => {
      const lane = inputs.filter((other) => sameTarget(other.input.target, item.input.target))
      const index = lane.findIndex((other) => other.input.message_id === item.input.message_id)
      const draft = editing?.id === item.input.message_id ? editing : null
      if (draft) return <ActionCard key={item.input.message_id} title={activityCopy.editDeferred} icon={Hourglass} actions={<>
        {button(item, { kind: 'edit', text: draft.text, attachments: item.input.attachments ?? [] }, activityCopy.saveEdit, { variant: 'secondary' })}
        <Button variant="ghost" disabled={busy !== null} onPress={() => setEditing(null)}><Text>{activityCopy.abandonEdit}</Text></Button>
      </>}><Textarea accessibilityLabel={activityCopy.editDeferred} value={draft.text} maxLength={100000} onChangeText={(text) => setEditing({ id: draft.id, text })} /></ActionCard>
      return <ActionCard key={item.input.message_id} title="已保存，稍后处理" icon={Hourglass} actions={<>
        {button(item, { kind: 'release' }, activityCopy.handleNow, { variant: 'secondary' })}
        <Button variant="ghost" disabled={lockedFor(item)} onPress={() => setEditing({ id: item.input.message_id, text: item.input.text })}><Text>{activityCopy.editInput}</Text></Button>
        {button(item, { kind: 'cancel' }, activityCopy.cancelDeferred)}
        {lane.length > 1 ? <>
          {button(item, { kind: 'move', before_message_id: lane[index - 1]?.input.message_id }, activityCopy.moveUp, { icon: ArrowUp, disabled: index <= 0 })}
          {button(item, { kind: 'move', ...(lane[index + 2] ? { before_message_id: lane[index + 2].input.message_id } : {}) }, activityCopy.moveDown, { icon: ArrowDown, disabled: index === lane.length - 1 })}
        </> : null}
      </>}><Text numberOfLines={3}>{item.input.text || attachmentCountLabel(item.input.attachments?.length ?? 0)}</Text></ActionCard>
    })}
    <ErrorText error={error} />
  </View>
}

/** Running tasks get a card; finished ones shrink to one line. Both open the details. */
/** `away`: its device is offline, so it waits for that device rather than spinning. */
function TaskCard({ work, state, stale, away, joined, botId, device, agent, progress }: { work: WorkRecord; state: string; stale: boolean; away: boolean; joined?: string; botId: string; device: string; agent: ProviderId | null; progress: string }) {
  const title = work.title || '任务'
  const active = taskActive(state)
  const open = active || state === 'waiting' || state === 'awaiting_confirmation' || state === 'awaiting_children'
  const failed = state === 'failed' || state === 'rejected' || state === 'dispatch_rejected'
  const href = `/b/${botId}/work/${work.work_id}` as const
  const meta = <View className="min-w-0 flex-row items-center gap-1">
    {agent ? <>
      <Icon as={providerIcons[agent]} className="size-3.5 text-muted" />
      <Text className="text-sm text-muted">{providerNames[agent]} ·</Text>
    </> : null}
    <Icon as={Laptop} className="size-3.5 text-muted" />
    <Text numberOfLines={1} className="shrink text-sm text-muted">{device}</Text>
    <Text className="text-sm text-muted">· {stale ? staleTaskLabel : away ? taskCopy.away : taskLabel(state)}</Text>
    <Elapsed dot start={work.dispatched_at_ms} end={work.finished_at_ms} active={(active || state === 'waiting') && !stale} />
  </View>
  if (!open) {
    // A failed task's text is what it said before failing, so its cause leads.
    const result = failed ? workFailure(work) : work.result_text ? work.result_text.split('\n')[0] : workFailure(work) || (state === 'interrupted' ? interruptedCopy.reason : '')
    const icon = state === 'interrupted' ? CircleStop : failed ? CircleX : CircleCheck
    return <Link href={href} asChild>
      <Pressable accessibilityRole="link" className={cn(touchRow, '-mx-2 flex-row items-start gap-2 rounded-control px-2 py-2 active:bg-surface-muted')}>
        <Icon as={icon} className={cn('mt-0.5 size-4', failed ? 'text-danger' : icon === CircleCheck ? 'text-success' : 'text-muted')} />
        <View className="min-w-0 flex-1">
          <Text numberOfLines={1} className="text-sm text-foreground">{title}</Text>
          {meta}
          {result ? <Text className="text-sm text-muted">{result}</Text> : null}
        </View>
        <Icon as={ChevronRight} className="mt-0.5 size-4 text-muted" />
      </Pressable>
    </Link>
  }
  return <Link href={href} asChild>
    <Pressable accessibilityRole="link" className="min-h-14 flex-row items-center gap-3 rounded-panel border border-border bg-surface px-4 py-2 active:bg-surface-muted">
      {/* Waiting on an answer, it only says so: the question card below asks. */}
      <Icon as={state === 'waiting' ? Hand : state === 'awaiting_children' ? Hourglass : away ? WifiOff : active && !stale ? LoaderCircle : CircleQuestionMark} className={cn('size-5', stale || state === 'awaiting_children' ? 'text-muted' : active ? 'text-foreground' : 'text-warning')} />
      <View className="min-w-0 flex-1 gap-0.5">
        <Text numberOfLines={1} className="font-medium">{title}</Text>
        {meta}
        {joined ? <View className="flex-row items-center gap-1"><Icon as={Link2} className="size-3.5 text-muted" /><Text numberOfLines={1} className="shrink text-sm text-muted">补充到「{joined}」</Text></View>
          : active && !stale && progress ? <Text numberOfLines={1} className="text-sm text-muted">{progress}</Text> : null}
      </View>
      <Icon as={ChevronRight} accessibilityLabel="详情" className="size-4 text-muted" />
    </Pressable>
  </Link>
}

/** A question still waiting, as one line leading to its card in the chat, where it is answered. */
function AskingLine({ question, botId }: { question: Data['questions'][number]; botId: string }) {
  const { ask } = questionParts(question.text)
  return <Link href={{ pathname: '/b/[botId]', params: { botId, message: `question:${question.question_id}` } }} asChild>
    <Pressable accessibilityRole="link" accessibilityLabel={`待回答：${ask}`} className={cn(touchRow, '-mx-2 flex-row items-center gap-2 rounded-control px-2 py-2 active:bg-surface-muted')}>
      <Icon as={MessageCircleQuestionMark} className="size-4 text-warning" />
      <Text numberOfLines={1} className="min-w-0 flex-1 text-sm font-medium text-foreground">{ask}</Text>
      <Icon as={ChevronRight} className="size-4 text-muted" />
    </Pressable>
  </Link>
}

function JobLine({ job }: { job: ManagerJob }) {
  const shared = useLive()
  const reason = job.failure ? cause(job.failure.kind, job.failure.detail) : ''
  const newest = shared?.data?.messages.at(-1)
  const retry = shared && newest?.role === 'user' && newest.message_id === job.message_id && !replyUnsettled(job)
    ? () => shared.retryReply(newest.message_id) : undefined
  return <View className="flex-row flex-wrap items-center gap-x-2 gap-y-1">
    <View className="flex-row items-center gap-1"><Icon as={CircleX} className="size-4 text-danger" /><Text className="text-sm text-danger">{conversationCopy.failedReply}</Text></View>
    {reason ? <Text className="shrink text-sm text-muted">{reason}</Text> : null}
    {shared ? retry ? <ActionButton variant="ghost" disabled={!shared.writable} action={retry}>重试</ActionButton> : <ActionButton variant="ghost" action={() => shared.refresh()}>{activityCopy.refresh}</ActionButton> : null}
  </View>
}

const confirmIcons: Record<WorkCheck['reason'], LucideIcon> = { offline: WifiOff, disconnected: Unplug, unverified: CircleQuestionMark }

/** The person says whether a work its device cannot report finished, or that a leftover program stopped. Nothing is re-run. */
export function ConfirmCard({ check }: { check: PendingCheck }) {
  const shared = useLive()
  const { directory } = useDevice()
  const [note, setNote] = useState('')
  if (!shared) return null
  const lookup = { nodes: shared.nodes, directory }
  if (check.kind === 'process') return <ActionCard icon={CircleQuestionMark} title="上次回复的程序还在运行"
    actions={<ActionButton disabled={!shared.writable} action={() => shared.confirmStopped(check)}>{activityCopy.confirmStopped}</ActionButton>} />
  const device = nodeName(check.target_node, lookup)
  if (check.kind === 'device') return <ActionCard icon={confirmIcons[check.reason]} title={`${check.works.length} 个任务`}>
    <Text>{confirmText(check, device)} · {activityCopy.theyFinishedAsk}</Text>
    {check.works.map((work) => <View key={work.work_id} className="gap-2">
      <Text numberOfLines={2} className="font-medium">{work.title || activityCopy.resultFallback}</Text>
      <View className="flex-row gap-2">
        <ActionButton variant="secondary" disabled={!shared.writable} action={() => shared.resolveCheck(work, 'interrupted', '')}>{activityCopy.unfinished}</ActionButton>
        <ActionButton disabled={!shared.writable} action={() => shared.resolveCheck(work, 'completed', '')}>{activityCopy.finished}</ActionButton>
      </View>
    </View>)}
  </ActionCard>
  const answer = (choice: 'completed' | 'interrupted') => () => shared.resolveCheck(check, choice, note)
  return <ActionCard icon={confirmIcons[check.reason]} title={check.title || activityCopy.resultFallback} actions={<>}
    <ActionButton variant="secondary" disabled={!shared.writable} action={answer('interrupted')}>{activityCopy.unfinished}</ActionButton>
    <ActionButton disabled={!shared.writable} action={answer('completed')}>{activityCopy.finished}</ActionButton>
  </>}>
    <Text>{confirmText(check, device)} · {activityCopy.itFinishedAsk}</Text>
    <Input accessibilityLabel="补充说明" placeholder={activityCopy.supplementNote} maxLength={2000} value={note} onChangeText={setNote} />
  </ActionCard>
}

/** What one turn changed in the bot, item by item; `overwritten` the changes another device replaced without seeing them. */
function ChangeCard({ records, schedules, overwritten }: { records: BotChangeRecord[]; schedules: readonly ScheduleView[]; overwritten: readonly Overwritten[] }) {
  return <Card className="gap-3">
    <View className="flex-row items-center gap-2">
      <Icon as={CircleCheck} className="size-4 text-success" />
      <Text role="heading" className="text-sm font-medium text-muted">{changeTitle(records.map((record) => record.change))}</Text>
    </View>
    {records.map((record) => <ChangeRows key={record.change_id} change={record.change} conversationId={record.conversation_id} schedules={schedules}
      overwritten={overwritten.filter((item) => item.change_id === record.change_id)} />)}
  </Card>
}

function ChangeRows({ change, conversationId, schedules, overwritten }: { change: BotChange; conversationId: string; schedules: readonly ScheduleView[]; overwritten: readonly Overwritten[] }) {
  const messages = useLive()?.data?.messages ?? []
  if (change.kind === 'profile') {
    const note = (field: Overwritten['field']) => {
      const item = overwritten.find((entry) => entry.field === field)
      return item ? <OverwrittenNote item={item} change={change} conversationId={conversationId} /> : null
    }
    return <>
      {change.name ? <ChangeRow icon={Bot} label="名称"><BeforeAfter before={change.name.before} after={change.name.after} />{note('name')}</ChangeRow> : null}
      {change.instructions ? <ChangeRow icon={ScrollText} label="说明">
        {lineDiff(change.instructions.before, change.instructions.after).slice(0, 6).map((line, index) =>
          <Text key={index} className={cn('text-sm', line.kind === 'added' ? 'text-foreground' : 'text-muted line-through')}>{line.kind === 'added' ? '+ ' : '- '}{line.text}</Text>)}
        {note('instructions')}
      </ChangeRow> : null}
      {change.model ? <ChangeRow icon={Cpu} label="模型" tag={providerNames[change.model.provider]}><BeforeAfter before={change.model.before || changeCopy.deviceDefault} after={change.model.after || changeCopy.deviceDefault} />{note('model')}</ChangeRow> : null}
      {change.reasoning_effort ? <ChangeRow icon={Cpu} label={changeCopy.reasoningEffort} tag={providerNames[change.reasoning_effort.provider]}><BeforeAfter before={change.reasoning_effort.before || changeCopy.deviceDefault} after={change.reasoning_effort.after || changeCopy.deviceDefault} />{note('reasoning_effort')}</ChangeRow> : null}
      {change.skills ? <ChangeRow icon={BookOpen} label="Skill"><BeforeAfter before={skillCount(change.skills.before)} after={skillCount(change.skills.after)} />{note('skills')}</ChangeRow> : null}
      {change.avatar ? <ChangeRow icon={Smile} label="长相"><AvatarChange edit={change.avatar} conversationId={conversationId} />{note('avatar')}</ChangeRow> : null}
    </>
  }
  if (change.kind === 'skill') {
    const skill = change.after ?? change.before!
    return <ChangeRow icon={BookOpen} label={skill.name} tag={!change.before ? changeCopy.newSkill : !change.after ? changeCopy.deleted : changeCopy.updated} removed={!change.after}>
      {change.after?.description ? <Text className="text-sm text-muted">{change.after.description}</Text> : null}
    </ChangeRow>
  }
  if (change.kind === 'memory') {
    const { before, after } = change
    if (!after) return <ChangeRow icon={NotebookPen} label={before!} tag={changeCopy.forgotten} removed />
    if (!before) return <ChangeRow icon={NotebookPen} label={after} tag={changeCopy.newNote} />
    return <ChangeRow icon={NotebookPen} label="笔记" tag={changeCopy.updated}><BeforeAfter before={before} after={after} /></ChangeRow>
  }
  const { before, after: next } = change
  const once = (next ?? before!).every_minutes === undefined
  const icon = once ? AlarmClock : Repeat
  const tag = !before ? (once ? '新提醒' : changeCopy.newSchedule) : !next ? changeCopy.deleted : before.enabled !== next.enabled ? (next.enabled ? changeCopy.restored : changeCopy.paused) : changeCopy.updated
  if (!next) return <ChangeRow icon={icon} label={before!.name} tag={tag} removed />
  const current = schedules.find((schedule) => schedule.schedule_id === change.schedule_id)
  const at = once ? next.first_run_at_ms : current?.enabled ? current.next_run_at_ms : null
  const fired = once ? firedAt(messages, change.schedule_id, (next ?? before!).first_run_at_ms) : null
  const when = fired !== null ? `已提醒 ${formatWhen(fired)}` : at !== null ? `${once ? '' : '下次 '}${formatWhen(at)}` : ''
  return <ChangeRow icon={icon} label={next.name} tag={tag}>
    <Text className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{[scheduleFrequency(next), next.enabled ? when : changeCopy.paused].filter(Boolean).join(' · ')}</Text>
    <Text numberOfLines={2} className="text-sm text-muted">{next.prompt}</Text>
  </ChangeRow>
}

const skillCount = (set: SkillSet) => set === null ? '全部' : `${set.length} 个`

/** Another device's write replaced this setting without seeing it: what it is now, and setting it back the usual way. */
function OverwrittenNote({ item, change, conversationId }: { item: Overwritten; change: BotChange; conversationId: string }) {
  const shared = useLive()
  const { directory } = useDevice()
  const bot = shared?.bots.find((entry) => entry.conversation_id === conversationId)
  const request = restoreRequest(item, change)
  const restore = async () => {
    if (!shared || !bot || !request) return
    if ('avatar' in request) await shared.setBotAvatar(conversationId, bot.avatar_version, request.avatar)
    else await shared.sendMessage(request.text)
  }
  return <View className="gap-1">
    <View className="flex-row gap-1.5">
      <Icon as={TriangleAlert} className="mt-0.5 size-4 text-warning" />
      <Text className="min-w-0 flex-1 text-sm text-warning">{overwriteCopy.line(item, bot?.name ?? '这个 Bot', nodeName(item.by, { nodes: shared?.nodes ?? [], directory }))}</Text>
    </View>
    {bot && request ? <ActionButton variant="ghost" size="sm" className="self-start" icon={Undo2} disabled={!shared?.writable} action={restore}>{overwriteCopy.restore}</ActionButton> : null}
  </View>
}

/** The face before and after, drawn and read out in words; spacing and tilt come from the bot's id, so a deleted bot's is a guess. */
function AvatarChange({ edit, conversationId }: { edit: AvatarEdit; conversationId: string }) {
  const botId = useLive()?.bots.find((bot) => bot.conversation_id === conversationId)?.bot_id ?? conversationId
  return <View accessible accessibilityRole="image" accessibilityLabel={avatarChangeWords(botId, edit.before, edit.after)} className="flex-row items-center gap-2">
    <BotFace bot={{ bot_id: botId, avatar: edit.before }} mood="idle" size={28} still />
    <Icon as={ArrowRight} className="size-4 text-muted" />
    <BotFace bot={{ bot_id: botId, avatar: edit.after }} mood="idle" size={28} still />
  </View>
}

function ChangeRow({ icon, label, tag, removed, children }: { icon: LucideIcon; label: string; tag?: string; removed?: boolean; children?: ReactNode }) {
  return <View className="flex-row gap-3">
    <Icon as={icon} className="mt-0.5 size-4 text-muted" />
    <View className="min-w-0 flex-1 gap-1">
      <Text><Text className={cn('font-medium', removed && 'text-muted line-through')}>{label}</Text>{tag ? <Text className="text-sm text-muted">  {tag}</Text> : null}</Text>
      {children}
    </View>
  </View>
}

function BeforeAfter({ before, after }: { before: string; after: string }) {
  return <View className="flex-row flex-wrap items-center gap-x-2">
    <Text className="text-muted">{before}</Text>
    <Icon as={ArrowRight} accessibilityLabel="改为" className="size-4 text-muted" />
    <Text>{after}</Text>
  </View>
}
