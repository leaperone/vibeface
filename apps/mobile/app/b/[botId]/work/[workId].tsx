import { useSelectionOwner } from '@/lib/use-selection-owner'
import { Elapsed } from '@/features/chat/elapsed'
import { Stack, useFocusEffect, useLocalSearchParams, useRouter } from 'expo-router'
import { Bot, Circle, CircleCheck, CircleDot, FolderOpen, Laptop, Link2, ListChecks, Play, RotateCw, SearchCheck, Settings, Square, type LucideIcon } from 'lucide-react-native'
import { useCallback, useRef, useState, type ReactNode } from 'react'
import { ScrollView, View } from 'react-native'
import { KeyboardAwareScrollView, type KeyboardAwareScrollViewRef } from 'react-native-keyboard-controller'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { outcomeUnknown, rawError, taskFailureFallback, workFailure } from '@vibeface/client/lib/errors.ts'
import { botCopy } from '@vibeface/client/workspace/bot-settings.ts'
import { agentLaneLabels, fixOnDevice, fixOnDeviceLabel, followUp, followUpRequest, interruptedCopy, nodeName, parseSummarySteps, progressLabel, promptSummary, queueHoldLabels, recentRecordsNotice, schedulerStatus, shownState, staleTaskLabel, summaryStepLabels, taskActive, taskAgent, taskLabel, taskStale, workComposerCopy, workCopy, workFollowUpActionLabel, workStopLabel, type FollowUp, type SummaryStep } from '@vibeface/client/workspace/labels.ts'
import { messageOf, providerNames } from '@vibeface/client/lib/node.ts'
import { projectName, questionFocusGoneInWork, questionFocusSyncPending, workApproval } from '@vibeface/client/workspace/questions.ts'
import { workChecks, type WorkCheck } from '@vibeface/client/workspace/model.ts'
import { ActionButton, ErrorText } from '@/components/action'
import { CopyableId, Details, EmptyState, providerIcons, toneText, type Tone } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useLive } from '@/data/live'
import { QuestionCard } from '@/features/chat/question-card'
import { ConfirmCard } from '@/features/chat/work'
import { cn } from '@/lib/utils'
import { Composer } from '@/features/chat/composer'
import { InputStatus } from '@/features/workspace/workspace'
import type { WorkDetail } from '@vibeface/client/workspace/types.ts'
import { subagentToolLabels, subagentUsageLabel } from '@vibeface/client/workspace/labels.ts'
import { promptIntent } from '@vibeface/client/chat/protocol.ts'
import type { PickedAttachment } from '@/data/types'

const tone = (state: string): Tone => state === 'failed' ? 'danger' : state === 'completed' ? 'success' : ['awaiting_confirmation', 'stop_timed_out'].includes(state) ? 'warning' : 'neutral'
type ComposerDraft = { text: string; files: PickedAttachment[]; workId: string; conversationId: string }

/** One task of a bot's chat, as the web's task panel: progress, result, stop and the details behind it. */
export default function TaskDetailRoute() {
  const { botId, workId, message } = useLocalSearchParams<{ botId: string; workId: string; message?: string }>()
  return <TaskDetail key={`${botId}:${workId}`} botId={botId} workId={workId} focus={message} />
}

function TaskDetail({ botId, workId, focus }: { botId: string; workId: string; focus?: string }) {
  const scroll = useRef<KeyboardAwareScrollViewRef>(null)
  const located = useRef('')
  const shared = useLive()
  const { directory, ready } = useDevice()
  const router = useRouter()
  const bot = shared?.bots.find((item) => item.bot_id === botId)
  const [error, setError] = useState<{ generation: number; botId: string; workId: string; text: string } | null>(null)
  const [detail, setDetail] = useState<{ generation: number; value: WorkDetail } | null>(null)
  const [retry, setRetry] = useState(0)
  const [text, setText] = useState('')
  const [files, setFiles] = useState<PickedAttachment[]>([])
  const filesRef = useRef(files)
  const selection = useSelectionOwner<PickedAttachment>(ready?.principal.network_id, () => { filesRef.current = []; setFiles([]) }, (cause) => setCleanupError(messageOf(cause)))
  const changeFiles = (next: PickedAttachment[]) => {
    if (filesRef.current === next) return
    if (!selection.current?.replace(next)) return
    filesRef.current = next
    draftRef.current = { ...draftRef.current, files: next }
    setFiles(next)
  }
  const changeText = (value: string) => { if (draftRef.current.text !== value) draftRef.current = { ...draftRef.current, text: value }; setText(value) }
  const [sendError, setSendError] = useState('')
  const [cleanupError, setCleanupError] = useState('')
  const conversationId = bot?.conversation_id ?? ''
  const draftRef = useRef<ComposerDraft>({ text, files, workId, conversationId })
  if (draftRef.current.text !== text || draftRef.current.files !== files || draftRef.current.workId !== workId || draftRef.current.conversationId !== conversationId) draftRef.current = { text, files, workId, conversationId }
  const savingDrafts = useRef(new Set<ComposerDraft>())
  const routeActive = useRef(false)
  const latest = useRef(shared)
  latest.current = shared
  useFocusEffect(useCallback(() => {
    const shared = latest.current
    if (!shared) return
    shared.setView('other')
    routeActive.current = true
    let alive = true
    const current = () => alive && shared.isCurrent()
    if (bot && shared.connectionOnline) {
      setError(null)
      void (async () => {
        if (!shared.synced || shared.conversationId !== bot.conversation_id || shared.data?.conversation?.conversation_id !== bot.conversation_id) await shared.selectBot(bot)
        if (!current()) return
        const value = await shared.readWork({ conversation_id: bot.conversation_id, work_id: workId })
        if (current()) { setDetail({ generation: shared.generation, value }); setError(null) }
      })().catch((cause: unknown) => {
        if (current()) setError({ generation: shared.generation, botId, workId, text: messageOf(cause, '读取工作') })
      })
    }
    return () => { alive = false; routeActive.current = false }
  }, [bot?.conversation_id, workId, shared?.generation, shared?.connectionOnline, shared?.data, shared?.openWorks, retry]))
  const readError = error?.generation === shared?.generation && error?.botId === botId && error.workId === workId ? error.text : null
  const loaded = detail?.generation === shared?.generation && detail?.value.work.conversation_id === bot?.conversation_id && detail?.value.work.work_id === workId ? detail.value.work : null
  const work = loaded ? { ...loaded, target: loaded.target ?? undefined } : null
  if (!shared || !bot || !work) return <><Stack.Screen options={{ title: '任务' }} /><EmptyState icon={ListChecks}
    title={readError ?? (!shared || !shared.connectionOnline ? workCopy.offlineUnknown : !bot ? botCopy.notFound : workCopy.reading)}
    action={shared?.connectionOnline && bot ? <Button variant="secondary" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button> : undefined} className="flex-1 justify-center" /></>

  const lookup = { nodes: shared.nodes, directory }
  const asking = workApproval({ work, conversationId: bot.conversation_id, questions: shared.questions, answered: shared.answered })
  const focusQuestion = focus?.startsWith('question:') ? focus.slice(9) : null
  const originalQuestion = focusQuestion ? shared.questions.find((question) => question.question_id === focusQuestion && question.conversation_id === work.conversation_id && question.target?.kind === 'work' && question.target.work_id === work.work_id) : null
  const question = focusQuestion ? originalQuestion : asking
  const shown = shownState(work, shared.nodes)
  const state = shown === 'running' && asking ? 'waiting' : shown
  const device = work.target_node
  const agent = taskAgent(work)
  const progress = shared.liveProgress.find((item) => item.kind === 'native' && item.work_id === workId && item.target_node === device)
  const canStop = state !== 'awaiting_confirmation' && !work.outcome && !work.stop && ['accepted', 'running'].includes(work.state)
  // A failed task's text is what it said before failing, so its cause leads and that text waits in 详细信息.
  const failed = ['failed', 'rejected', 'dispatch_rejected'].includes(state)
  const result = failed ? workFailure(work) || taskFailureFallback : work.result_text || workFailure(work) || (state === 'completed' ? '没有返回文字' : state === 'interrupted' ? interruptedCopy.reason : '')
  // It may have done its writes anyway, so it is checked first; running it again could do them twice.
  const unknown = state === 'dispatch_unverified' || outcomeUnknown(work.failure, work.failure_reason)
  // Stopping one input steered into a turn stops every work sharing that turn.
  const sharing = work.turn_id ? shared.openWorks.filter((item) => item.conversation_id === work.conversation_id && item.work_id !== work.work_id && !item.outcome && item.thread_id === work.thread_id && item.turn_id === work.turn_id) : []
  const active = taskActive(state)
  const next = followUp(state, unknown)
  const taskTarget = work.target?.kind === 'task' || work.target?.kind === 'channel_task' ? work.target : null
  const followUpLabel = workFollowUpActionLabel({ unknown, next, hasTaskTarget: Boolean(taskTarget), state })
  // Its device cannot say whether it finished, so the person settles it here as in the chat; nothing is re-run.
  const check = state === 'awaiting_confirmation' ? workChecks([{ ...work, conversation_id: bot.conversation_id }], shared.nodes).find((item): item is WorkCheck => item.kind === 'work') : undefined
  const asked = promptSummary(work.prompt, work.title)
  const plan = parseSummarySteps(work.summary)
  const coordination = work.coordination_job
  const canContinue = !work.outcome && !work.stop && ["accepted", "running"].includes(work.state)
  // A work whose result is unknown may still write; new input waits until the result is checked.
  const inputPaused = !canContinue && (!work.outcome || unknown || work.outcome === "unverified")
  const inputIntent = canContinue || inputPaused ? promptIntent(text) : "new_task"
  const recordsNotice = recentRecordsNotice(shared.connectionOnline, shared.synced)
  return <KeyboardAwareScrollView ref={scroll} keyboardShouldPersistTaps="handled" bottomOffset={16} contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12">
    <Stack.Screen options={{ title: work.title || '任务' }} />
    <Button variant="ghost" className="self-start" accessibilityLabel={`打开所属 Bot ${bot.name}`} onPress={() => router.push(`/b/${bot.bot_id}`)}><Icon as={Bot} /><Text>{bot.name}</Text></Button>
    <Text className="text-sm text-muted">{workCopy.historySource}</Text>
    <Button variant="ghost" className="self-start" disabled={!shared.connectionOnline} onPress={() => setRetry((value) => value + 1)}><Text>{workCopy.reread}</Text></Button>
    {recordsNotice ? <Text className="text-sm text-warning">{recordsNotice}</Text> : null}
    {readError ? <View className="gap-2"><Text className="text-danger">{readError}</Text><Button variant="secondary" className="self-start" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button></View> : null}
    <View className="gap-1">
      {taskStale(state, shared.connectionOnline && shared.synced) ? <Text className="font-medium text-muted">{staleTaskLabel}</Text> : <Text className={cn('font-medium', toneText[tone(state)])}>{taskLabel(state)}</Text>}
      <Elapsed start={work.dispatched_at_ms} end={work.finished_at_ms} active={taskActive(shown) && !taskStale(shown, shared.connectionOnline && shared.synced)} />
      {device || work.cwd || agent ? <View className="flex-row flex-wrap items-center gap-x-3 gap-y-1">
        {agent ? <Meta icon={providerIcons[agent]} label="AI">{providerNames[agent]}</Meta> : null}
        {device ? <Meta icon={Laptop} label="设备">{nodeName(device, lookup)}</Meta> : null}
        {work.cwd ? <Meta icon={FolderOpen} label="项目">{projectName(work.cwd)}</Meta> : null}
      </View> : null}
      {progress?.status && active && progress.status !== 'awaiting_input' && progressLabel(progress.status) !== '进行中' ? <Text className="text-sm text-muted">{progressLabel(progress.status)}</Text> : null}
      {plan ? <Details label={workCopy.planSummary(plan.length)} open={active}><SummarySteps steps={plan} /></Details> : !progress?.text && work.summary && active ? <Text selectable className="mt-2">{work.summary}</Text> : null}
      {progress?.text ? <ScrollView nestedScrollEnabled className="mt-3 max-h-96 rounded-panel bg-surface-muted" contentContainerClassName="p-3">
        <Text selectable className="font-mono text-sm">{progress.text}</Text>
      </ScrollView> : null}
    </View>
    {detail?.value.subagents.length ? <Details label={workCopy.claudeSubagents(detail.value.subagents.length)}><View className="gap-4">{detail.value.subagents.map(({ attempt_id, progress }) => <View key={`${attempt_id}:${progress.parent_tool_use_id}`} className="gap-1">
      <Text className="font-medium">{taskLabel(progress.status)}</Text>
      <Text selectable className="text-sm text-muted">{workCopy.parentCall(progress.parent_tool_use_id, attempt_id)}</Text>
      <Text className="text-sm">{subagentUsageLabel(progress.usage)}</Text>
      {progress.tools.map(tool => <Text key={tool.tool_use_id} className="text-sm">{subagentToolLabels[tool.kind]} · {taskLabel(tool.status)}</Text>)}
    </View>)}</View></Details> : null}
    {work.kind === 'task' ? <Details label={workCopy.coordinationRound}>
      {coordination ? <>
        <Text>{!shared.connectionOnline || !shared.synced || shared.nodes.find((node) => node.device_id === device)?.online === false ? workCopy.unknownRecent : schedulerStatus(coordination.state).label}{coordination.lane ? ` · ${agentLaneLabels[coordination.lane]}` : ''}</Text>
        {coordination.hold_reason ? <Text>{queueHoldLabels[coordination.hold_reason]}</Text> : null}
      </> : <Text>{workCopy.missingCoordination}</Text>}
      <Text className="text-sm text-muted">{workCopy.queueNote}</Text>
    </Details> : null}
    {asked.summary ? <Section title={workCopy.askedHeading}><Text selectable>{asked.summary}</Text></Section> : null}
    {result && !active ? <Section title={!failed && (work.result_text || state === 'completed') ? '结果' : '原因'}><Text selectable className={cn(failed && 'text-danger')}>{result}</Text></Section> : null}
    {check ? <ConfirmCard check={check} /> : null}
    {question || focusQuestion ? <View onLayout={focusQuestion ? ({ nativeEvent }) => { if (located.current !== focusQuestion) { located.current = focusQuestion; const y = Math.max(0, nativeEvent.layout.y - 16); requestAnimationFrame(() => scroll.current?.scrollTo({ y, animated: false })) } } : undefined}>{question ? <QuestionCard key={question.question_id} question={question} inTask /> : <Text role="status" className="text-sm text-muted">{!shared.synced ? questionFocusSyncPending : questionFocusGoneInWork}</Text>}</View> : null}
    {canStop && sharing.length ? <Section title={workCopy.stopTogetherHeading}>
      {sharing.map((item) => <View key={item.work_id} className="flex-row items-center gap-2">
        <Icon as={Link2} className="size-4 text-muted" /><Text numberOfLines={1} className="shrink">{item.title || '任务'}</Text>
      </View>)}
    </Section> : null}
    {canStop ? <ActionButton variant="secondary" className="self-start" icon={Square} iconClassName="fill-foreground" disabled={!shared.writable} action={() => shared.interruptWork(work.work_id)}>
      {workStopLabel(sharing.length)}
    </ActionButton> : null}
    {failed && device && fixOnDevice(work) ? <Button variant="secondary" className="self-start" onPress={() => router.push(device === ready?.entry.device_id ? '/ai' : `/device/${device}`)}>
      <Icon as={Settings} /><Text>{fixOnDeviceLabel(nodeName(device, lookup))}</Text>
    </Button> : null}
    {failed || unknown || state === 'interrupted' ? <ActionButton variant="secondary" className="self-start" icon={followUpIcons[next]} disabled={!shared.writable}
      action={async () => {
        if (unknown) { await shared.refresh(); setRetry((value) => value + 1); return }
        let revision: number | undefined
        if (taskTarget) {
          const state = await shared.readWorkspaceState({ task_id: taskTarget.task_id })
          const task = state.tasks.find((item) => item.task_id === taskTarget.task_id)
          if (!task) throw new Error(workCopy.queryTaskFirst)
          if (task.action !== 'continue') { router.push(`/task/${task.task_id}`); return }
          revision = task.revision
        }
        const request = followUpRequest(next, work)
        await shared.sendMessage(request, [], undefined, { target: taskTarget ?? { kind: 'work', work_id: workId }, intent: taskTarget ? 'continue' : 'new_task', ...(revision === undefined ? {} : { expected_revision: revision }), conversation_id: work.conversation_id, onSaved: (saved) => { if (!routeActive.current || !shared.isCurrent()) return; if (saved.target.kind === 'task' || saved.target.kind === 'channel_task') router.push(`/task/${saved.target.task_id}`) } })
      }}>{followUpLabel}</ActionButton> : null}
    <Details>
      {asked.folded ? <Detail label={workCopy.originalPromptLabel}>{work.prompt}</Detail> : null}
      {failed && work.result_text ? <Detail label={workCopy.existingOutput}>{work.result_text}</Detail> : null}
      {work.failure_reason && rawError(work.failure_reason) ? <Detail label={workCopy.originalError}>{work.failure_reason}</Detail> : null}
      {work.cwd ? <Detail label="文件夹" mono>{work.cwd}</Detail> : null}
      <View className="gap-0.5">
        <Text className="text-sm text-muted">{workCopy.taskId}</Text>
        <CopyableId value={work.work_id} label={workCopy.taskId} />
      </View>
    </Details>
    {shared.pendingMessages.filter((item) => item.target.kind === 'work' && item.target.work_id === workId).map((item) => <InputStatus key={item.message_id} pending={item} />)}
    <Composer value={text} onChange={changeText} files={files} onFiles={changeFiles} onPickFiles={(added) => { if (!selection.current) throw new Error('附件选择已结束，请重新选择。'); changeFiles([...filesRef.current, ...added]) }} attachmentScope={JSON.stringify([ready?.principal.network_id ?? '', conversationId, ['work', workId]])} blocked={inputPaused ? (unknown || work.outcome === 'unverified' ? workCopy.checkBeforeContinue : workCopy.cannotSupplement) : shared.canSaveMessages ? null : shared.readOnlyNotice || shared.writeNotice || '尚未完成首读'} sending={false} label={workComposerCopy(inputIntent, work.title).label} sendLabel={workComposerCopy(inputIntent, work.title).send} onSend={() => {
      const submittedDraft = draftRef.current
      if (savingDrafts.current.has(submittedDraft)) return
      savingDrafts.current.add(submittedDraft)
      const { text: submitted, files: selectedFiles } = submittedDraft
      const owner = selection.current!
      setSendError('')
      const save = () => shared.sendMessage(submitted, selectedFiles.map((file) => ({ name: file.name, arrayBuffer: file.arrayBuffer })), undefined, { target: { kind: 'work', work_id: workId }, intent: inputIntent, conversation_id: work.conversation_id, supersede: true, onSaved: (saved) => { if (!routeActive.current || !shared.isCurrent() || draftRef.current !== submittedDraft) return; if (saved.target.kind === 'task' || saved.target.kind === 'channel_task') router.push(`/task/${saved.target.task_id}`) } })
      void (selectedFiles.length ? owner.use(save) : save()).then((saved) => { if (saved && selection.current === owner && draftRef.current === submittedDraft) { setText((current) => current === submitted ? '' : current); if (filesRef.current === selectedFiles) changeFiles([]) } }).catch((cause) => setSendError(messageOf(cause))).finally(() => { savingDrafts.current.delete(submittedDraft) })
    }}>{sendError || cleanupError ? <ErrorText error={sendError || cleanupError} /> : null}</Composer>
  </KeyboardAwareScrollView>
}

const followUpIcons: Record<FollowUp, LucideIcon> = { check: SearchCheck, resume: Play, retry: RotateCw }

const steps: Record<SummaryStep['state'], { icon: LucideIcon; label: string }> = {
  done: { icon: CircleCheck, label: summaryStepLabels.done }, current: { icon: CircleDot, label: summaryStepLabels.current }, pending: { icon: Circle, label: summaryStepLabels.pending },
}

function SummarySteps({ steps: items }: { steps: SummaryStep[] }) {
  return <View className="gap-2">{items.map((item, index) => <View key={index} accessible accessibilityLabel={`${steps[item.state].label} ${item.text}`} className="flex-row items-start gap-2">
    <Icon as={steps[item.state].icon} className={cn('mt-0.5 size-4', item.state === 'done' ? 'text-success' : item.state === 'current' ? 'text-info' : 'text-muted')} /><Text selectable className="min-w-0 flex-1">{item.text}</Text>
  </View>)}</View>
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return <View className="gap-2">
    <Text role="heading" className="text-lg font-medium">{title}</Text>
    {children}
  </View>
}

function Meta({ icon, label, children }: { icon: LucideIcon; label: string; children: string }) {
  return <View accessible accessibilityLabel={`${label} ${children}`} className="min-w-0 shrink flex-row items-center gap-1">
    <Icon as={icon} className="size-4 text-muted" />
    <Text numberOfLines={1} className="shrink text-sm text-muted">{children}</Text>
  </View>
}

function Detail({ label, mono, children }: { label: string; mono?: boolean; children: string }) {
  return <View className="gap-0.5">
    <Text className="text-sm text-muted">{label}</Text>
    <Text selectable className={cn(mono && 'font-mono text-sm')}>{children}</Text>
  </View>
}
