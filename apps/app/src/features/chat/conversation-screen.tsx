import { BotFace,botMood } from '@/components/app/bot-face'
import { Elapsed } from "@/features/workspace/elapsed.tsx"
import { PromptInput } from '@/components/arc/conversation-composer'
import { Chat,type ChatEntry } from '@/components/arc/conversation-thread'
import { ActionCard,Dot,EmptyState,InlineError,PageActions,PrimaryMark } from '@/components/arc/product-kit'
import { RoutedAction } from "@/components/arc/routed-action"
import { ActionButton } from '@/features/workspace/present'
import { IgnoreQuestions,QuestionCard } from '@/features/workspace/question-card'
import { ConfirmCard } from '@/features/workspace/task-activity'
import { InputQueue,WorkspaceInputStatus } from '@/features/workspace/workspace-chat'
import { WorkspaceTaskPill } from '@/features/workspace/workspace-tasks'
import { ChatSkeleton,ConnectionNotice,useCreateBot } from '@/features/workspace/workspace-shell'
import { terms } from '@/lib/glossary'
import { webPlatform } from '@/lib/platform'
import { Link,useNavigate,useRouterState } from '@tanstack/react-router'
import { awaitsDevice,botCanSend,botReach,botReachCopy,canRetryJob,canSend,composerHint,inputIntentLabel,promptIntent,reachDevice,replyUnsettled,runtimeLabel,starterExamples,unnamedBot } from '@vibeface/client/chat/protocol.ts'
import { useNotificationRecord } from '@vibeface/client/chat/use-notification-record.ts'
import { useHistoryLocation } from '@vibeface/client/chat/use-history-location.ts'
import { chatTimeline,firstUnread,heldMessages,mergedOutcomes,streamReplaced,unrepliedFailures } from '@vibeface/client/chat/timeline.ts'
import { activeHandoffs,besideStream,emptyHandoffs,latestAssistantTime,pendingOnTheWay,presenceOwnRow,presenceTicks,replyConnection,replyDuration,replyPresence } from '@vibeface/client/chat/presence.ts'
import { requestRuns,runOutcome,taskOpen } from '@vibeface/client/chat/runs.ts'
import { routineState } from '@vibeface/client/chat/companion-recap.ts'
import { cooperationExamples,createdWelcomeLine,firstCooperationCopy,useFirstCooperation } from '@vibeface/client/chat/first-cooperation.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { setUpOnManager } from '@vibeface/client/identity/copy.ts'
import { failureText,taskError } from '@vibeface/client/lib/errors.ts'
import { botCopy,placeChanges,routineTargetLabel,scheduleName,scheduleTrigger } from '@vibeface/client/workspace/bot-settings.ts'
import { useWorkspace } from '@vibeface/client/workspace/context.tsx'
import { activityCopy,activityTriggerLabel,chatTaskState,conversationCopy,nodeName,ownerAwayTitle,staleTaskLabel,taskActive,taskCopy,taskLabel,taskStale } from '@vibeface/client/workspace/labels.ts'
import { botReadiness,historySections,pendingChecks } from '@vibeface/client/workspace/model.ts'
import { byTaskUrgency,taskNeedsPerson } from '@vibeface/client/workspace/presentation.ts'
import { awaitsAnswer,foldAnswers,questionParts,workApproval } from '@vibeface/client/workspace/questions.ts'
import { networkKey,storageOf } from '@vibeface/client/workspace/storage.ts'
import { inJobGroup,type InputTarget,type ManagerJob,type PendingMessage,type Question,type SentBotMessage,type WorkRecord } from '@vibeface/client/workspace/types.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import buttonStyles from '@vibeface/uiarc/button/button.module.css'
import { Drawer,DrawerContent } from "@vibeface/uiarc/drawer/drawer.tsx"
import { ArrowRightLeft,Bot,ChevronRight,CircleCheck,CircleQuestionMark,CircleStop,CircleX,Crown,Hourglass,Laptop,ListChecks,LoaderCircle,MessageCircleQuestionMark,MessageSquare,MessageSquareOff,MessageSquareReply,Paperclip,Plus,RotateCcw,Send,Unplug,WifiOff } from 'lucide-react'
import { useEffect,useMemo,useRef,useState,type ReactNode,type RefObject } from 'react'
import { ChangeCard } from './change-card'
import './chat.css'
import type { ChatMessage } from '@vibeface/client/chat/types.ts'
import { HistoryControls } from './history-controls'
import { ReplyPresenceLine } from './elements/reply-presence'
import { HandoffStrip } from './elements/handoff-strip'
import { QuoteBar } from './elements/quote'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'

const emptyList: never[] = []
// The translated cause alone: an unknown one reads as its own first line, not the generic sentence above it.
const failureReason = (raw: string) => taskError(raw).split('\n').at(-1) ?? ''
// The owner wrote the reply but it has not synced here yet; its streamed text stands in until it lands.
type ComposerDraft = { text: string; files: File[]; target: string; conversationId: string }

function NoBot() {
  const { bots } = useWorkspace()
  const create = useCreateBot()
  return bots.length
    ? <EmptyState icon={Bot} title={botCopy.notFound} className="my-auto" action={<RoutedAction variant="secondary" to="/">查看 Bot</RoutedAction>} />
    : <EmptyState icon={Bot} title={conversationCopy.noBots} description="给你的 Bot 起个名字，接着交代你想完成的事。" className="my-auto" action={<Button type="button" onClick={create}><Plus aria-hidden="true" />新 Bot</Button>} />
}

/** `missing`: the route names a bot this network does not have. */
export function ConversationScreen({ missing = false, active }: { missing?: boolean; active: boolean }) {
  const workspace = useWorkspace()
  const generation = workspace.generation
  const navigate = useNavigate()
  const pathname = useRouterState({ select: (state) => state.location.pathname })
  const routeRoutine = useRouterState({ select: (state) => 'routine' in state.location.search && typeof state.location.search.routine === 'string' ? state.location.search.routine : null })
  const routeMessage = useRouterState({ select: (state) => 'message' in state.location.search && typeof state.location.search.message === 'string' ? state.location.search.message : null })
  const routeNotification = useRouterState({ select: (state) => 'notification' in state.location.search && typeof state.location.search.notification === 'string' ? state.location.search.notification : null })
  const { directory, ready } = useDevice()
  const draftStorage = storageOf(webPlatform.storage)
  const draftKey = networkKey('bot-drafts', ready?.principal.network_id ?? '')
  const [drafts, setDrafts] = useState<Map<string, string>>(() => { const stored = draftStorage.readStorage(draftKey, {}); return stored && typeof stored === 'object' && !Array.isArray(stored) ? new Map(Object.entries(stored).filter((entry): entry is [string, string] => typeof entry[1] === 'string')) : new Map() })
  const [sendError, setSendError] = useState<unknown>(null)
  const [files, setFiles] = useState<File[]>([])
  // The message the next send replies to; it belongs to this chat and clears once a send carrying it is saved.
  const [quoting, setQuoting] = useState<ChatMessage | null>(null)
  const [selectedMainTarget, setSelectedTarget] = useState('main')
  const selectedTarget = routeRoutine ? `routine:${routeRoutine}` : selectedMainTarget
  const [activityOpen, setActivityOpen] = useState(false)
  // The control that opened the activity drawer gets focus back, or the header button once it is gone, unless a link in it navigated away.
  const activityFrom = useRef<HTMLElement | null>(null)
  const openActivity = (from: HTMLElement | null) => { activityFrom.current = from; setActivityOpen(true) }
  const { conversationId, data, chatSlot } = workspace
  const pendingMessages = workspace.pendingMessages.filter((item) => item.conversation_id === conversationId && item.target.kind === 'bot_main')
  const bot = workspace.selectedBot
  const text = drafts.get(conversationId) ?? ''
  const draftRef = useRef<ComposerDraft>({ text, files, target: selectedTarget, conversationId })
  if (draftRef.current.text !== text || draftRef.current.files !== files || draftRef.current.target !== selectedTarget || draftRef.current.conversationId !== conversationId) draftRef.current = { text, files, target: selectedTarget, conversationId }
  const draft = draftRef.current
  const savingDrafts = useRef(new Set<ComposerDraft>())
  const jobs = data?.scheduler?.jobs ?? emptyList
  const unanswered = data?.scheduler?.unanswered ?? []
  const activeJobs = jobs.filter((job) => inJobGroup('unfinished', job.state))
  const checks = pendingChecks(data, workspace.nodes, conversationId)
  const live = workspace.liveProgress.filter((progress) => progress.kind === 'manager' && progress.conversation_id === conversationId && progress.text && !streamReplaced(jobs, data?.messages ?? [], progress.trigger))
  const gate = { ...chatSlot, hasConversation: Boolean(conversationId), loaded: Boolean(data) }
  const reach = botReach(workspace.nodes), agentReady = botCanSend(reach)
  const inputTarget: InputTarget | null = bot ? selectedTarget.startsWith('routine:') ? { kind: 'routine', bot_id: bot.bot_id, trigger: selectedTarget.slice(8) } : { kind: 'bot_main', bot_id: bot.bot_id } : null
  const canQueueBotMessage = inputTarget?.kind === 'bot_main' && workspace.canQueueLocalMainMessages
  const sendDisabled = (!workspace.canSaveMessages && !canQueueBotMessage) || !bot || !canSend({ ...gate, busy: false })
  const botBusy = activeJobs.length > 0
  // Supplementing a work happens on its own page; this composer sends to the main chat, or to the routine it was opened for.
  const targetBusy = inputTarget?.kind === 'routine' ? Boolean(data?.scopeJobs.some((job) => job.trigger === inputTarget.trigger && inJobGroup('unfinished', job.state))) : botBusy
  const intent = promptIntent(text)
  const targetLabel = inputTarget?.kind === 'routine' ? routineTargetLabel(scheduleName(inputTarget.trigger, data?.bot_settings, data?.changes)) : bot?.name ?? 'Bot'
  const stopJob = jobs.find((job) => data?.scheduler?.capabilities?.cancel === true && inJobGroup('stoppable', job.state))
  const lookup = { nodes: workspace.nodes, directory }

  const pendingRow = (message: ChatMessage, retry?: () => Promise<void>): ChatEntry => ({ key: message.message_id, anchor: message.role === 'user', message, retry, conversationId })
  const interruptedRow = (reply: (typeof workspace.interrupted)[number]): ChatMessage => ({ message_id: `interrupted:${reply.trigger}`, event_hash: `interrupted:${reply.trigger}`, role: 'assistant', text: reply.text, created_at_ms: 0, state: 'interrupted' })

  const works = data?.works ?? []
  // A running turn paused on an approval reads as waiting; a steered input names the task it joined.
  const currentWorks = new Set(workspace.openWorks?.filter((work) => work.conversation_id === conversationId).map((work) => work.work_id))
  const confirming = new Set(checks.flatMap((check) => check.kind === 'work' ? [check.work_id] : check.kind === 'device' ? check.works.map((work) => work.work_id) : []))
  const tasks: TaskRow[] = works.map((work) => {
    const shown = chatTaskState(work, works, workspace.nodes)
    const asking = workApproval({ work, conversationId, questions: data?.questions ?? [], answered: workspace.answered })
    const state = shown === 'running' && asking ? 'waiting' : shown
    const attention = state === 'waiting' || confirming.has(work.work_id) || currentWorks.has(work.work_id) && (taskStale(state, workspace.connectionOnline) || ['failed', 'rejected', 'dispatch_rejected', 'dispatch_unverified', 'unknown', 'unverified', 'awaiting_confirmation'].includes(state))
    const stale = taskStale(state, workspace.connectionOnline) || !workspace.connectionOnline && state === 'awaiting_children'
    const away = state === 'dispatch_waiting' && workspace.nodes.some((node) => node.device_id === work.target_node && !node.online)
    return { id: work.work_id, state, attention, stale, away, device: work.target_node, work }
  })
  const byId = new Map(tasks.map((task) => [task.id, task]))

  const changes = data?.changes ?? emptyList
  const placedChanges = useMemo(() => placeChanges(data?.messages ?? [], changes), [data?.messages, changes])

  // Questions sit where they were asked; an answer shows inside its question.
  const questions = data?.questions ?? emptyList
  const folded = useMemo(() => foldAnswers(data?.messages ?? [], questions), [data?.messages, questions])
  const merged = useMemo(() => mergedOutcomes(jobs), [jobs])
  const timeline = useMemo(() => chatTimeline(data?.messages ?? [], [
    ...questions.map((question) => ({ key: `question:${question.question_id}`, created_at_ms: question.created_at_ms, waiting: awaitsAnswer(question, workspace.answered, folded.answers), node: <div id={`question-${question.question_id}`} className="scroll-mb-4"><QuestionCard question={question} answer={folded.answers.get(question.question_id)} /></div> })),
  ], merged), [data?.messages, questions, workspace.answered, folded, merged])

  // One request reads as one run in the activity drawer: its tasks, what the bot wrote other bots for it and what it asked.
  // A run spins only while one of its tasks spins as its row shows it, so an offline device or a stale state never reads as progress.
  const grouped = requestRuns({ messages: data?.messages ?? emptyList, works, sent: data?.sent ?? emptyList, questions, jobs, underWay: (work) => {
    const task = byId.get(work.work_id)
    return Boolean(task && taskActive(task.state) && !task.stale && !task.away)
  } })
  const sentRow = (item: SentBotMessage) => <SentToBot key={item.message_id} sent={item} to={workspace.bots.find((bot) => bot.conversation_id === item.to) ?? { name: unnamedBot }} />
  const runs: RunGroup[] = grouped.runs.map((run) => {
    const runTasks = run.works.flatMap((work) => byId.get(work.work_id) ?? [])
    // A question still waiting is answered in the chat, so here it is one line leading there; a settled one shows its result.
    const asking = run.questions.filter((question) => awaitsAnswer(question, workspace.answered, folded.answers))
    const active = run.active && workspace.connectionOnline
    return {
      id: run.message_id, text: run.text, files: run.files, active, asking, tasks: runTasks,
      ended: !active && !asking.length && runTasks.every((task) => !task.attention && !task.stale && !taskOpen(task.state)),
      rest: <>{run.sent.map(sentRow)}{run.questions.filter((question) => !asking.includes(question)).map((question) => <QuestionCard key={question.question_id} question={question} answer={folded.answers.get(question.question_id)} inTask />)}</>,
    }
  })

  // 重试 sits on the newest reply when it failed or was stopped; it reads the conversation again first and words what it sends by what the reply may have done.
  const newest = data?.messages.at(-1)
  const endedAsk = newest && ['failed', 'stopped', 'interrupted'].includes(newest.status ?? '') ? newest.in_reply_to : undefined
  const retryOf = (messageId: string | undefined) => messageId && !sendDisabled && !jobs.some((job) => job.message_id === messageId && replyUnsettled(job))
    ? async () => { setSendError(null); await workspace.retryReply(messageId) } : undefined
  const retry = retryOf(endedAsk)
  const failures = unrepliedFailures(jobs, data?.messages ?? [])
  // A message sent while the bot replies waits behind that reply, so it shows after it until its own turn starts.
  const held = heldMessages(jobs)
  const entries: ChatEntry[] = []
  const waiting: ChatEntry[] = []
  // The newest reply failed with no 重试, or the newest supplement's outcome is unknown: it can only be read again.
  let requery = false
  for (const message of timeline.messages) {
    const start = entries.length
    for (const aside of timeline.before.get(message.message_id) ?? []) entries.push(aside)
    const schedule = message.role === 'assistant' ? scheduleTrigger(message.in_reply_to) : null
    const detail = jobs.find((job) => job.reply_message_id === message.message_id)?.failure?.detail
    if (schedule) {
      // A schedule run has no message of the person; its reply stands alone and the tasks it started follow it.
      entries.push({ key: message.message_id, message, schedule: scheduleName(schedule, data?.bot_settings, changes), detail })
    } else if (!folded.hidden.has(message.message_id)) entries.push({ ...pendingRow(merged.has(message.message_id) ? { ...message, state: 'merged', merged: merged.get(message.message_id) } : message, message.message_id === newest?.message_id ? retry : undefined), detail })
    const recordedJob = jobs.find((job) => job.reply_message_id === message.message_id || !job.reply_message_id && job.message_id === message.message_id)
    if (message.message_id === newest?.message_id && !retry && (message.status === 'failed' && !recordedJob?.pending_check && (!recordedJob || !canRetryJob(recordedJob)) || merged.has(message.message_id) && (merged.get(message.message_id) ?? 'unknown') === 'unknown')) requery = true
    for (const job of failures.get(message.message_id) ?? []) {
      // A reply that ended with no message of its own: 重试 sits on this line while the message is the newest.
      const again = message.role === 'user' && message.message_id === newest?.message_id ? retryOf(message.message_id) : undefined
      entries.push({ key: `job:${job.trigger}`, node: <JobLine job={job} retry={again} refresh={() => workspace.refresh()} /> })
    }
    for (const reply of workspace.interrupted) if (reply.after === message.message_id) entries.push(pendingRow(interruptedRow(reply), message.message_id === newest?.message_id ? retryOf(message.message_id) : undefined))
    const hold = held.get(message.message_id)
    if (hold) waiting.push(...entries.splice(start).map((entry) => 'message' in entry && entry.message.message_id === message.message_id ? { ...entry, message: { ...entry.message, state: hold } } : entry))
  }
  entries.push(...timeline.rest)
  for (const reply of workspace.interrupted) if (!reply.after || !data?.messages.some((message) => message.message_id === reply.after)) entries.push(pendingRow(interruptedRow(reply)))
  for (const pending of pendingMessages) if (!data?.messages.some((message) => message.message_id === pending.message_id)) entries.push(pendingRow({ message_id: pending.message_id, event_hash: pending.message_id, role: 'user', text: pending.text, created_at_ms: pending.created_at_ms, state: 'sending', ...(pending.quotes ? { quotes: pending.quotes } : {}) }))
  for (const progress of live) entries.push(pendingRow({ message_id: progress.key, event_hash: progress.key, role: 'assistant', text: progress.text, created_at_ms: 0, state: 'streaming' }))

  const owner = data?.conversation?.owner
  const here = workspace.nodes.find((node) => node.device_id === data?.local_node)
  const ownerAway = Boolean(owner && here && (botReadiness(here) === 'ready' || botReadiness(here) === 'unverified') && owner !== here.device_id && !workspace.nodes.some((node) => node.device_id === owner && node.online && !node.revoked))
  const lastUnanswered = data?.messages.filter((message) => unanswered.includes(message.message_id)).at(-1)
  const remote = data?.scheduler?.remote
  // A question waiting on the person is the status already; a spinner under it would say the bot is still thinking.
  const toAnswer = routeRoutine ? [] : questions.filter((question) => awaitsAnswer(question, workspace.answered, folded.answers))
  const asked = toAnswer[0]
  // The row under the newest message says what is recorded about it, from the send itself onward; a streaming reply carries only what its text does not show.
  const awaited = !routeRoutine && newest?.role === 'user' && !newest.answers ? newest : null
  const onTheWay = routeRoutine ? [] : pendingOnTheWay(pendingMessages, data?.messages ?? [])
  const sentAt = (id: string) => data?.messages.find((message) => message.message_id === id)?.created_at_ms
  const latestAssistantAt = latestAssistantTime(data?.messages)
  const askingWorkIds = new Set(tasks.filter((task) => task.state === 'waiting').map((task) => task.id))
  const now = Date.now()
  const handoffs = bot ? activeHandoffs({
    works, nodes: workspace.nodes, progress: workspace.liveProgress, online: workspace.connectionOnline,
    askingWorkIds, deviceName: (id) => nodeName(id, lookup), now,
  }) : emptyHandoffs
  const runningHandoffs = handoffs.items.filter((item) => item.active).length
  // Only what the clock alone can change keeps it running, so a long queue hold does not redraw the chat every few seconds.
  // It only redraws: each render reads the time itself, so a reading taken while the clock was off never decides a phase.
  useNow(5000, !routeRoutine && Boolean(conversationId) && (handoffs.needsClock || presenceTicks({
    conversationId: conversationId ?? '', pending: onTheWay, newestSent: awaited, jobs, progress: workspace.liveProgress, works, latestAssistantAt, sentAt, now,
  })))
  const presence = asked || !conversationId ? null : replyPresence({
    conversationId, pending: onTheWay, newestSent: awaited, jobs, progress: workspace.liveProgress, works, latestAssistantAt, sentAt, now,
    connection: replyConnection(workspace.connectionOnline, remote?.reachable),
  })
  const showPresenceRow = Boolean(presence && presenceOwnRow(presence, live.length > 0))
  if (!routeRoutine && bot && handoffs.items.length) entries.push({
    key: 'handoffs',
    node: <HandoffStrip handoffs={handoffs} botId={bot.bot_id} onOpenActivity={openActivity} hideReassurance={Boolean(showPresenceRow && (presence?.hint || presence?.phase === 'offline'))} />,
  })
  // While the last reply still streams, a new message's own wait gets its own row instead of sitting under that reply.
  if (presence && showPresenceRow) entries.push({ key: 'activity', node: <ReplyPresenceLine presence={presence} bot={bot} /> })
  else if (presence && besideStream(presence.phase)) for (const entry of entries) if ('message' in entry && entry.message.state === 'streaming') entry.presence = presence
  const answered = newest?.role === 'assistant' && newest.in_reply_to ? entries.find((entry) => 'message' in entry && entry.message.message_id === newest.message_id) : undefined
  if (answered && 'message' in answered) answered.took = replyDuration(data?.messages.find((message) => message.message_id === newest?.in_reply_to)?.created_at_ms, newest!.created_at_ms) ?? undefined
  entries.push(...waiting)
  // One card is ignored on the card; a pile gets one action for all of it, at the end where the person is.
  if (toAnswer.length > 1) entries.push({ key: 'ignore-questions', node: <div className="flex justify-end"><IgnoreQuestions questions={toAnswer} /></div> })
  // The replies and questions this chat's badge counted when it came on screen start under 新消息.
  const unread = firstUnread(timeline, workspace.fresh, (aside) => 'waiting' in aside && aside.waiting === true && workspace.fresh.has(aside.key))
  const unreadAt = unread ? entries.findIndex((entry) => entry.key === ('key' in unread ? unread.key : unread.message_id)) : -1
  if (unreadAt >= 0) entries.splice(unreadAt, 0, { key: 'unread', node: <p className="flex items-center gap-3 text-sm text-foreground before:h-px before:flex-1 before:bg-foreground/40 after:h-px after:flex-1 after:bg-foreground/40">新消息</p> })

  // What waits on the person besides a question lives under 要处理 in the activity drawer, and the header badge counts it; a question waits in the chat itself.
  const reconciling = jobs.filter((job) => job.state === 'reconciling' || job.pending_check)
  const undecided = (pending: PendingMessage) => pending.rejected || pending.delivery === 'unknown' || pending.receipt?.stage === 'unknown'
  const inputStatus = (pending: PendingMessage) => <div key={pending.message_id} className="grid gap-2"><p className="line-clamp-2 text-sm">{pending.text}</p><WorkspaceInputStatus pending={pending} /></div>
  const ownerUnknown = Boolean(remote && !remote.reachable && !ownerAway && newest?.role === 'user')
  const cards = [
    ownerAway && owner && here ? <ActionCard key="owner" icon={WifiOff} title={ownerAwayTitle(nodeName(owner, lookup))} actions={
      <ActionButton variant="primary" disabled={!workspace.writable} action={() => workspace.takeOver()}><ArrowRightLeft aria-hidden="true" />换到 {nodeName(here.device_id, lookup)}</ActionButton>
    } /> : null,
    unanswered.length ? <ActionCard key="unanswered" icon={MessageSquareReply} title={unanswered.length > 1 ? `${unanswered.length} 条消息没等到回复` : '这条消息没等到回复'} actions={<>
      <ActionButton variant="ghost" disabled={!workspace.writable} action={() => workspace.settleUnanswered(unanswered, 'dismiss')}>不回复</ActionButton>
      <ActionButton variant="primary" disabled={!workspace.writable || !agentReady} action={() => workspace.settleUnanswered(unanswered, 'reply')}>{here ? <><Laptop aria-hidden="true" />由 {nodeName(here.device_id, lookup)} 回复</> : '现在回复'}</ActionButton>
    </>}>{lastUnanswered ? <p className="line-clamp-2 text-secondary">{lastUnanswered.text}</p> : null}</ActionCard> : null,
    ...checks.map((check) => <ConfirmCard key={check.check_id} check={check} />),
    remote && ownerUnknown ? <ActionCard key="owner-unknown" icon={Unplug} title={`${nodeName(remote.owner, lookup)} 连不上，回复情况未知`} /> : null,
    ...reconciling.map((job) => <ActionCard key={`reconcile:${job.trigger}`} icon={CircleQuestionMark} title={activityCopy.reconcilingTitle} actions={<ActionButton action={() => workspace.refresh()}>{activityCopy.refresh}</ActionButton>}><p className="text-secondary">可能已经执行过，先查看结果，再决定是否重试。</p></ActionCard>),
    ...pendingMessages.filter(undecided).map(inputStatus),
  ].filter(Boolean)
  // Waiting tasks surface as question cards and confirming ones as ConfirmCards; the rest are counted here. The owner-unknown card has no action.
  const attention = cards.length - (ownerUnknown ? 1 : 0) + (requery && !reconciling.length ? 1 : 0) + tasks.filter((task) => task.attention && task.state !== 'waiting' && !confirming.has(task.id)).length
  const sending = pendingMessages.filter((pending) => !undecided(pending))
  const changeGroups = [...placedChanges.first, ...[...placedChanges.after.values()].flat()]
  const runtime = jobs.filter((job) => job.runtime).at(-1)?.runtime

  const notice = !workspace.connectionOnline ? ''
    : workspace.readOnlyNotice ? workspace.readOnlyNotice
    : workspace.writeNotice ? '同步中，稍后可发送' : ''
  const reason = composerHint({ ...gate, bot: reach })
  const needsSetup = Boolean(bot && !agentReady)
  const setupDevice = reachDevice(workspace.nodes, reach) ?? ready?.entry.device_id
  const away = reach === 'offline'
  const setupTo = setupDevice ? '/devices/$deviceId' : '/devices'
  const canSetUp = ready?.principal.can_manage === true || ready?.principal.source === 'local_session'

  // This screen stays mounted, hidden, on other routes, so leaving this chat or route closes the drawer and drops its focus return.
  useEffect(() => { setActivityOpen(false); activityFrom.current = null }, [conversationId, pathname])
  // Picked files belong to the bot they were picked for.
  useEffect(() => { setSendError(null); setFiles([]); setQuoting(null); setSelectedTarget('main') }, [conversationId])
  useEffect(() => { if (routeRoutine) setSelectedTarget('main') }, [routeRoutine])
  const location = useHistoryLocation({ workspace, active, focus: routeRoutine ? null : routeMessage, found: entries.some((entry) => entry.key === routeMessage || 'message' in entry && entry.message.message_id === routeMessage) })
  // Nothing pushes a device's bot readiness, so while a device that could reply to an open bot is not ready, read it again every 10s, or every 2s while it starts.
  const latest = useRef(workspace)
  latest.current = workspace
  useEffect(() => () => { for (const section of historySections) latest.current.cancelHistory(section) }, [conversationId, workspace.generation, active])
  const awaiting = Boolean(bot) && awaitsDevice(reach), starting = reach === 'starting'
  useEffect(() => {
    if (!awaiting) return
    // A read still running is left to finish, so a slow one never queues a follow-up that reports its failure.
    const read = () => { if (latest.current.isCurrent() && !latest.current.refreshing) void latest.current.refresh().catch(() => {}) }
    read()
    const timer = setInterval(read, starting ? 2000 : 10000)
    return () => clearInterval(timer)
  }, [awaiting, starting])

  function clearSentDraft(id: string, sent: string) {
    setDrafts((current) => {
      if (current.get(id)?.trim() !== sent.trim()) return current
      const next = new Map(current)
      next.delete(id)
      draftStorage.writeStorage(draftKey, Object.fromEntries(next))
      return next
    })
  }
  const chooseInput = (target: string) => {
    if (!workspace.isCurrent() || latest.current.conversationId !== conversationId || latest.current.generation !== generation) return
    if (target !== selectedTarget && savingDrafts.current.has(draft)) { setSendError(new Error(conversationCopy.draftSavingSwitch)); return }
    setSelectedTarget(target)
    if (routeRoutine && target !== selectedTarget && bot) void navigate({ to: '/b/$botId', params: { botId: bot.bot_id }, search: {}, replace: true }).catch(setSendError)
  }
  const setText = (value: string) => setDrafts((current) => { const next = new Map(current).set(conversationId, value); draftStorage.writeStorage(draftKey, Object.fromEntries(next)); return next })
  const welcome = useFirstCooperation(webPlatform.storage, { networkId: ready?.principal.network_id ?? '', deviceId: ready?.principal.device_id ?? '', botId: bot?.bot_id ?? '' }, Boolean(active && !routeRoutine && data?.history.messages.complete && !entries.length))
  const quote = (message: ChatMessage) => {
    setQuoting(message)
    // The menu hands focus back to the message as it closes; the composer takes it after.
    setTimeout(() => document.getElementById('message-text')?.focus())
  }
  const chooseFirst = (example: string) => { if (text.trim() || files.length) return; setText(example); welcome.dismiss(); document.getElementById('message-text')?.focus() }

  if (missing) return <section className="conversation-screen" aria-label="对话"><Chat key="missing" entries={[]} empty={<NoBot />} /></section>
  const history = active && bot ? <TaskHistory key={`task-history:${conversationId}`} tasks={tasks} runs={runs} botId={bot.bot_id} attention={attention} running={runningHandoffs} open={activityOpen} onOpenChange={setActivityOpen} onOpen={openActivity} from={activityFrom}
    before={<>
      {cards.length || requery ? <ActivitySection title="要处理">{cards}{requery && !reconciling.length ? <div className="grid gap-2"><p className="text-sm text-secondary">再查一次只会更新记录，不会重新执行。</p><ActionButton variant="ghost" className="justify-self-start" disabled={!workspace.connectionOnline} action={() => workspace.refresh()}>{activityCopy.refresh}</ActionButton></div> : null}</ActivitySection> : null}
      {sending.length ? <ActivitySection title="发送中">{sending.map(inputStatus)}</ActivitySection> : null}
      {inputTarget ? <InputQueue target={inputTarget} /> : null}
    </>}
    after={<>
      {changeGroups.length ? <ActivitySection title={conversationCopy.recentChanges}>{changeGroups.map((records) => <ChangeCard key={records[0].change_id} records={records} schedules={data?.bot_settings?.schedules ?? []} overwritten={data?.overwritten ?? []} />)}</ActivitySection> : null}
      {grouped.loose.sent.length ? <ActivitySection title="发给其他 Bot">{grouped.loose.sent.map(sentRow)}</ActivitySection> : null}
      {runtime ? <ActivitySection title={conversationCopy.runtimeInfo}><p className="text-sm text-secondary">{runtimeLabel(runtime)}</p></ActivitySection> : null}
    </>} /> : null
  if (bot && !data) return <section className="conversation-screen" aria-label="对话">{history}<ChatSkeleton /></section>

  if (data && historySections.some((section) => !data.history[section].complete)) entries.unshift({ key: 'history-controls', node: <HistoryControls key={`${workspace.generation}:${conversationId}`} workspace={workspace} /> })
  return (
    <section className="conversation-screen" aria-label="对话" onKeyDown={(event) => { if (event.key === 'Escape' && quoting && !event.defaultPrevented && event.target instanceof HTMLElement && event.target.id === 'message-text') { event.preventDefault(); setQuoting(null) } }}>
      {history}
      {location.kind !== 'found' ? <div role="status" className="mx-auto flex w-full max-w-3xl flex-wrap items-center gap-2 px-4 py-2 text-sm text-secondary"><p>{location.text}</p>{location.kind === 'failed' ? <Button type="button" variant="secondary" size="sm" onClick={location.retry}>{conversationCopy.relocateRecord}</Button> : null}</div> : null}
      {routeRoutine && bot ? <RoutineRecord workspace={workspace} botId={bot.bot_id} trigger={routeRoutine} notificationId={routeNotification} /> : <Chat
        key={conversationId}
        entries={entries}
        remember
        onQuote={inputTarget ? quote : undefined}
        focus={routeMessage ?? undefined}
        empty={bot ? <div className="mx-auto my-auto grid w-full min-w-0 max-w-md justify-items-center gap-4 px-4 py-12 text-center">
          <BotFace bot={bot} mood={botMood(bot, workspace)} size={96} />
          <div className="grid min-w-0 max-w-full justify-items-center gap-1">
            <h2 className="max-w-full text-lg font-medium [overflow-wrap:anywhere]">{bot.name}</h2>
            {workspace.primary === bot.conversation_id ? <PrimaryMark labeled /> : null}
          </div>
          {starting ? <p role="status" className="flex items-center gap-1.5 text-secondary"><LoaderCircle aria-hidden="true" className={`size-4 shrink-0 ${workspace.connectionOnline ? 'animate-spin' : ''}`} />{botReachCopy.starting}</p>
            : needsSetup ? <>
            <p className="flex items-center gap-1.5 text-secondary"><MessageSquareOff aria-hidden="true" className="size-4 shrink-0" />{botReachCopy.cannotReply}</p>
            {away || canSetUp ? <RoutedAction to={setupTo} params={{ deviceId: setupDevice ?? '' }} search={{ bot: bot.bot_id }}><Bot aria-hidden="true" />{away ? botReachCopy.viewDevice : botReachCopy.setup}</RoutedAction>
              : <p className="flex items-center gap-1.5 text-sm text-secondary"><Crown aria-hidden="true" className="size-4 shrink-0" />{setUpOnManager((directory?.members ?? []).filter((member) => member.manage).map((member) => member.name))}</p>}
          </>
            : !text.trim() && !welcome.show ? <div className="grid min-w-0 max-w-full gap-2">
              <div className="flex flex-wrap justify-center gap-2">
                {starterExamples({ project: Boolean(bot.project), attachments: files.length > 0, canRun: agentReady }).map((example) => <button key={example} type="button" className={`${buttonStyles.button} ${buttonStyles.secondary} h-auto max-w-full whitespace-normal! py-2! [overflow-wrap:anywhere]`} onMouseDown={(event) => event.preventDefault()} onClick={() => { setText(example); document.getElementById('message-text')?.focus() }}>{example}</button>)}
              </div>
            </div> : null}
          {welcome.show ? <div className="grid w-full gap-3 text-left">
            <p className="text-sm text-secondary">{createdWelcomeLine(workspace.connectionOnline && agentReady)}</p>
            <h3 className="font-medium">{firstCooperationCopy.firstAsk}</h3>
            <div className="flex flex-wrap gap-2">{starterExamples({ project: Boolean(bot.project), attachments: files.length > 0, canRun: agentReady }).map(example => <Button key={example} type="button" variant="secondary" className="h-auto! max-w-full whitespace-normal! py-2!" disabled={Boolean(text.trim() || files.length)} onClick={() => chooseFirst(example)}>{example}</Button>)}</div>
            <h3 className="font-medium">{firstCooperationCopy.agreement} <span className="text-sm text-secondary">{firstCooperationCopy.optional}</span></h3>
            <div className="flex flex-wrap gap-2">{cooperationExamples.map(example => <Button key={example.label} type="button" variant="secondary" disabled={Boolean(text.trim() || files.length)} onClick={() => chooseFirst(botCopy.saveInstructions(example.text))}>{example.label}</Button>)}</div>
            <p className="text-sm text-secondary">{firstCooperationCopy.draftHint}</p>
            <Button type="button" variant="ghost" size="sm" className="justify-self-start" onClick={welcome.dismiss}>{firstCooperationCopy.skip}</Button>
          </div> : null}
        </div> : workspace.synced ? <NoBot /> : null}
      />}
      {bot && inputTarget ? <PromptInput
        id="message-text"
        above={!workspace.connectionOnline || quoting ? <>{!workspace.connectionOnline ? <ConnectionNotice /> : null}{quoting ? <QuoteBar message={quoting} botName={bot.name} onCancel={() => { setQuoting(null); document.getElementById('message-text')?.focus() }} /> : null}</> : null}
        value={text}
        hint={notice}
        reason={reason}
        disabled={sendDisabled}
        label={`发给 ${targetLabel}`}
        sendLabel={inputIntentLabel(intent, targetBusy)}
        target={inputTarget.kind === 'routine' ? <span className="min-w-0 flex-1 truncate text-sm text-secondary">{targetLabel}</span> : undefined}
        onStop={workspace.writable && (inputTarget.kind === 'bot_main' ? stopJob : targetBusy) ? () => { setSendError(null); workspace.stopInputTarget({ target: inputTarget }).catch(setSendError) } : undefined}
        onChange={setText}
        files={files}
        onFiles={setFiles}
        onSubmit={() => {
          if (sendDisabled || !text.trim() && !files.length) return
          const submittedDraft = draft
          if (savingDrafts.current.has(submittedDraft)) return
          savingDrafts.current.add(submittedDraft)
          setSendError(null)
          const submittedFiles = files, submittedQuote = quoting?.message_id
          workspace.sendMessage(text, submittedFiles, undefined, { target: inputTarget, intent, conversation_id: conversationId, supersede: true, quotes: submittedQuote, onSaved: (input) => { if (!workspace.isCurrent() || latest.current.conversationId !== conversationId || latest.current.view !== "chat" || draftRef.current !== submittedDraft) return; clearSentDraft(conversationId, text); setFiles((current) => current === submittedFiles ? [] : current); if (submittedQuote) setQuoting((current) => current?.message_id === submittedQuote ? null : current); if (input.target.kind === "task" || input.target.kind === "channel_task") void navigate({ to: "/tasks/$taskId", params: { taskId: input.target.task_id } }) } }).then((sent) => { if (sent && workspace.isCurrent()) { if (latest.current.conversationId !== conversationId || draftRef.current === submittedDraft) clearSentDraft(conversationId, text); if (draftRef.current === submittedDraft) { setFiles((current) => current === submittedFiles ? [] : current) } if (submittedQuote) setQuoting((current) => current?.message_id === submittedQuote ? null : current) } }).catch(setSendError).finally(() => { savingDrafts.current.delete(submittedDraft) })
        }}
      >
        <InlineError error={sendError} className="basis-full" />
        {inputTarget.kind === 'routine' ? <Button type="button" variant="ghost" size="sm" onClick={() => chooseInput('main')}>{conversationCopy.backToMain}</Button> : null}
        {needsSetup && !starting && !activeJobs.some((job) => inJobGroup('executing', job.state)) && entries.length && !notice ? <Link to={setupTo} params={{ deviceId: setupDevice ?? '' }} search={{ bot: bot?.bot_id }} className="inline-flex items-center gap-0.5 font-medium text-foreground underline-offset-4 hover:underline max-md:min-h-11">{botCopy.goSetup}<ChevronRight aria-hidden="true" className="size-3.5" /></Link> : null}
      </PromptInput> : null}
    </section>
  )
}

/** `stale`: the connection is down, so its state is not known; `away`: it waits for a device that is offline. */
type TaskRow = { id: string; state: string; attention: boolean; stale: boolean; away: boolean; device: string; work: WorkRecord }
/**
 * One request of the person and what it turned into: its tasks, the questions still waiting (`asking`), then `rest`, the messages
 * to other bots and the settled questions. `ended`: nothing of it runs or waits on the person, so it folds to its heading.
 */
type RunGroup = { id: string; text: string; files: boolean; active: boolean; ended: boolean; tasks: TaskRow[]; asking: Question[]; rest: ReactNode }

function TaskIcon({ state, stale, away = false }: { state: string; stale: boolean; away?: boolean }) {
  const failed = ['failed', 'rejected', 'dispatch_rejected'].includes(state)
  const Icon = stale ? CircleQuestionMark : away ? WifiOff : state === 'completed' ? CircleCheck
    : failed ? CircleX : state === 'interrupted' ? CircleStop
    : state === 'waiting' ? terms.approval.icon : state === 'awaiting_children' ? Hourglass
    : taskActive(state) ? LoaderCircle : CircleQuestionMark
  return <Icon aria-hidden="true" className={`size-4 shrink-0 ${state === 'completed' ? 'text-success' : failed ? 'text-danger' : state === 'waiting' ? 'text-warning' : !stale && !away && taskActive(state) ? 'animate-spin text-info motion-reduce:animate-none' : 'text-secondary'}`} />
}

function ActivitySection({ title, children }: { title: string; children: ReactNode }) {
  return <section className="grid gap-3"><h3 className="text-sm font-medium text-secondary">{title}</h3>{children}</section>
}

/**
 * The header's 动态 drawer: what waits on the person and what is in flight (`before`), this chat's tasks, then records (`after`).
 * The tasks no request of the person started come first under 任务, then `runs`, the others grouped under their request; all newest first.
 */
function TaskHistory({ tasks, runs, botId, attention, running, open, onOpenChange, onOpen, from, before, after }: { tasks: TaskRow[]; runs: RunGroup[]; botId: string; attention: number; running: number; open: boolean; onOpenChange: (open: boolean) => void; onOpen: (from: HTMLElement | null) => void; from: RefObject<HTMLElement | null>; before: ReactNode; after: ReactNode }) {
  const workspace = useWorkspace()
  const { directory } = useDevice()
  const trigger = useRef<HTMLButtonElement>(null)
  useEffect(() => () => { from.current = null }, [])
  const leave = () => { from.current = null; onOpenChange(false) }
  // The ended runs the person opened, by request.
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set())
  const inRun = new Set(runs.flatMap((run) => run.tasks.map((task) => task.id)))
  const loose = tasks.filter((task) => !inRun.has(task.id)).reverse()
  const conversations = byTaskUrgency((workspace.workspaceState?.tasks ?? []).filter((task) => task.owner_bot === botId))
  // A task conversation waiting on the person also waits in 待处理, so it marks 动态 as well.
  const marked = attention + conversations.filter(taskNeedsPerson).length
  const row = (task: TaskRow) => {
    const { stale, away } = task
    return <li key={task.id}><Link to="/b/$botId/work/$workId" params={{ botId, workId: task.id }} onClick={leave} className="-mx-2 flex min-h-11 min-w-0 items-start gap-2 rounded-control px-2 py-3 hover:bg-surface-muted/60 active:bg-surface-muted">
      <TaskIcon state={task.state} stale={stale} away={away} />
      <span className="grid min-w-0 flex-1 gap-1"><span className="break-words font-medium">{task.work.title || '任务'}</span><span className="flex min-w-0 flex-wrap gap-x-1 text-sm text-secondary"><span>{stale ? staleTaskLabel : away ? taskCopy.away : taskLabel(task.state)}</span><span aria-hidden="true">·</span><span className="min-w-0 break-words">{nodeName(task.device, { nodes: workspace.nodes, directory })}</span><Elapsed dot start={task.work.dispatched_at_ms} end={task.work.finished_at_ms} active={(taskActive(task.state) || task.state === 'waiting') && !stale} /></span></span>
      <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    </Link></li>
  }
  const triggerLabel = activityTriggerLabel(marked, running)
  return <>
    <PageActions><Button ref={trigger} type="button" variant="ghost" size="sm" aria-label={triggerLabel} title={triggerLabel} onClick={() => onOpen(trigger.current)}><span className="relative inline-flex"><ListChecks aria-hidden="true" />{marked ? <Dot tone="warning" className="absolute -end-1 -top-1 ring-2 ring-surface" /> : running ? <Dot tone="info" className="absolute -end-1 -top-1 ring-2 ring-surface" /> : null}</span></Button></PageActions>
    <Drawer open={open} onOpenChange={onOpenChange}>
      <DrawerContent title={conversationCopy.activity} className="!w-full min-w-0 gap-0 sm:!max-w-md" onCloseAutoFocus={(event) => { event.preventDefault(); if (from.current) (from.current.isConnected ? from.current : trigger.current)?.focus({ preventScroll: true }) }}>
        <div className="grid content-start gap-6">
          {workspace.connectionOnline && workspace.incomplete ? <p role="status" className="text-sm text-secondary">同步中</p> : null}
          {before}
          {!workspace.data ? <p role="status" className="text-sm text-secondary">正在读取</p> : <>
            {/* Tasks no request of the person started come first, so one still running is not buried under past requests. */}
            {loose.length ? <ActivitySection title="任务"><ul className="divide-y">{loose.map(row)}</ul></ActivitySection> : null}
            {runs.map((run) => {
              const folded = run.ended && !unfolded.has(run.id)
              const result = run.ended && run.tasks.length ? runOutcome(run.tasks.map((task) => task.state)) : null
              const Mark = run.files ? Paperclip : MessageSquare
              return <section key={run.id} className="grid min-w-0 gap-3">
                <h3 className="flex min-w-0 items-center gap-2 text-sm font-medium text-foreground">
                  <Mark aria-hidden="true" className="size-4 shrink-0 text-secondary" />
                  <Link to="/b/$botId" params={{ botId }} search={{ message: run.id }} onClick={leave} title={run.text} className="hit-area relative flex min-w-0 rounded-control underline-offset-4 hover:underline"><span className="truncate">{run.text}</span></Link>
                  {run.active ? <><LoaderCircle aria-hidden="true" className="size-4 shrink-0 animate-spin text-info motion-reduce:animate-none" /><span className="sr-only">{taskLabel('running')}</span></> : null}
                  {result ? <><TaskIcon state={result} stale={false} /><span className="sr-only">{taskLabel(result)}</span></> : null}
                  {run.ended ? <Button type="button" variant="ghost" size="sm" className="ms-auto shrink-0" aria-expanded={!folded} aria-label={folded ? '展开' : '收起'} title={folded ? '展开' : '收起'}
                    onClick={() => setUnfolded((current) => { const next = new Set(current); if (folded) next.add(run.id); else next.delete(run.id); return next })}>
                    <ChevronRight aria-hidden="true" className={`size-4 transition-transform duration-200 motion-reduce:transition-none ${folded ? '' : 'rotate-90'}`} />
                  </Button> : null}
                </h3>
                {folded ? null : <>
                  {run.tasks.length ? <ul className="divide-y">{run.tasks.map(row)}</ul> : null}
                  {run.asking.map((question) => <Link key={question.question_id} to="/b/$botId" params={{ botId }} search={{ message: `question:${question.question_id}` }} onClick={leave} className="-mx-2 flex min-h-11 min-w-0 items-center gap-2 rounded-control px-2 py-2 hover:bg-surface-muted/60 active:bg-surface-muted">
                    <MessageCircleQuestionMark aria-hidden="true" className="size-4 shrink-0 text-warning" /><span className="sr-only">待回答：</span>
                    <span className="min-w-0 flex-1 truncate font-medium">{questionParts(question.text).ask}</span>
                    <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
                  </Link>)}
                  {run.rest}
                </>}
              </section>
            })}
          </>}
          {conversations.length ? <ActivitySection title="任务对话"><ul className="divide-y">{conversations.map((task) => <li key={task.task_id}><Link to="/tasks/$taskId" params={{ taskId: task.task_id }} onClick={leave} className="-mx-2 flex min-h-11 min-w-0 items-start gap-2 rounded-control px-2 py-3 hover:bg-surface-muted/60 active:bg-surface-muted">
            <span className="grid min-w-0 flex-1 gap-1"><span className="break-words font-medium">{task.title}</span>{task.waiting_reason ? <span className="break-words text-sm text-warning">{task.waiting_reason}</span> : null}</span><WorkspaceTaskPill task={task} />
            <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
          </Link></li>)}</ul></ActivitySection> : null}
          {after}
        </div>
      </DrawerContent>
    </Drawer>
  </>
}

/** Shaped like a message from another bot, its name above the text, so both directions read as one kind of thing. */
function SentToBot({ sent, to }: { sent: SentBotMessage; to: { name: string; bot_id?: string } }) {
  return <div className="flex min-w-0 flex-col items-start gap-1">
    <p className="flex min-w-0 max-w-full items-center gap-1.5 text-sm text-secondary">
      <Send aria-hidden="true" className="size-4 shrink-0" />
      <span className="shrink-0">发给</span>
      {to.bot_id ? <Link to="/b/$botId" params={{ botId: to.bot_id }} className="hit-area relative flex min-w-0 font-medium text-foreground underline-offset-4 hover:underline"><span className="truncate">{to.name}</span></Link>
        : <span className="min-w-0 truncate font-medium text-foreground">{to.name}</span>}
    </p>
    <p className="line-clamp-3 min-w-0 max-w-[85%] whitespace-pre-wrap rounded-panel border px-4 py-2 [overflow-wrap:anywhere] sm:max-w-[75%]" title={sent.text}>{sent.text}</p>
  </div>
}

/** `retry`: 重试, only offered while its message is the newest. */
function JobLine({ job, retry, refresh }: { job: ManagerJob; retry?: () => Promise<void>; refresh: () => Promise<void> }) {
  return <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-sm">
    <span className="flex shrink-0 items-center gap-1 text-danger"><CircleX aria-hidden="true" className="size-4 shrink-0" />{conversationCopy.failedReply}</span>
    {job.failure ? <span className="min-w-0 truncate text-secondary" title={job.failure.detail}>{failureText(job.failure.kind) || failureReason(job.failure.detail)}</span> : null}
    {retry ? <ActionButton variant="ghost" className="-ms-1" action={retry}><RotateCcw aria-hidden="true" />重试</ActionButton> : <ActionButton variant="ghost" action={refresh}>{activityCopy.refresh}</ActionButton>}
  </div>
}


function RoutineRecord({ workspace, botId, trigger, notificationId }: { workspace: ReturnType<typeof useWorkspace>; botId: string; trigger: string; notificationId: string | null }) {
  const record = useNotificationRecord({ workspace, conversationId: workspace.conversationId, target: { kind: 'routine', bot_id: botId, trigger }, notificationId })
  const state = routineState(workspace.data, trigger, workspace.connectionOnline && workspace.dataOrigin === 'network')
  return <div className="mx-auto grid w-full max-w-3xl gap-3 overflow-y-auto px-4 py-6" aria-label={conversationCopy.routineRecord}>
    <h2 className="text-sm font-medium">{scheduleName(trigger, workspace.data?.bot_settings, workspace.data?.changes)}</h2>
    {state ? <p role="status" className="text-sm text-secondary">{state} · {conversationCopy.routineExecution}</p> : null}
    {record.kind === 'record' ? record.content.kind === 'question' ? <QuestionCard question={record.content.question} /> : <Chat entries={[{ key: record.content.message.message_id, message: record.content.message }]} empty={null} /> : <p role="status" className="text-sm text-secondary">{!notificationId && state ? conversationCopy.unreadRoundResult : record.text}</p>}
    {record.kind === 'failed' ? <Button type="button" variant="secondary" onClick={record.retry}>{conversationCopy.rereadRecord}</Button> : null}
  </div>
}
