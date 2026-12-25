import { Card } from '@/components/arc/surface'
import { elapsedLabel } from '@vibeface/client/workspace/elapsed.ts'
import { HistoryControls } from '@/features/chat/history-controls'
import { Stack, useFocusEffect, useLocalSearchParams } from 'expo-router'
import { Bot, CalendarClock, CircleHelp, Laptop, ListChecks, MessagesSquare, Send, type LucideIcon } from 'lucide-react-native'
import { useCallback, useRef, useState, type ReactNode } from 'react'
import { View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { unnamedBot } from '@vibeface/client/chat/protocol.ts'
import { messageOf, providerNames } from '@vibeface/client/lib/node.ts'
import { botCopy, formatWhen, scheduleFrequency, scheduleNextRunSuffix } from '@vibeface/client/workspace/bot-settings.ts'
import { collaborationCopy, contextBytesLine, contextCopy, contextCoverageLabels, contextDynamicFingerprintLine, contextGenerationInvalidated, contextIndexLabels, contextStableFingerprintLine, contextStageMissing, contextStages, memoryConflictLabel, memoryConflictRecordLine, externalSessionLabels, externalSessionStatus, nativeSessionObservation, nodeName, openBackgroundWorkLabel, queueHoldLabels, recentRecordsNotice, remoteMemoryConflictLabel, schedulerStatus, sessionConfigCarryoverCopy, shownState, staleTaskLabel, taskLabel, taskStale } from '@vibeface/client/workspace/labels.ts'
import { steeringSupplementReceiptLine } from '@vibeface/client/workspace/presentation.ts'
import { awaitsAnswer } from '@vibeface/client/workspace/questions.ts'
import type { BotRecord, ConversationPayload, ManagerJob } from '@vibeface/client/workspace/types.ts'
import { Details, EmptyState, providerIcons, SettingsGroup, SettingsRow } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Text } from '@/components/arc/text'
import { Input } from '@/components/arc/input'
import { useLive } from '@/data/live'
import { MemorySummary } from '@/features/chat/memory-summary'
import { InputStatus, ScopeSources } from '@/features/workspace/workspace'

/** Read the selected Bot's parsed shared snapshot without acknowledging its chat. */
export default function BotContext() {
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const shared = useLive()
  const bot = shared?.bots.find((item) => item.bot_id === botId)
  const [error, setError] = useState<{ generation: number; botId: string; text: string } | null>(null)
  const [retry, setRetry] = useState(0)
  const latest = useRef(shared)
  latest.current = shared
  useFocusEffect(useCallback(() => {
    const shared = latest.current
    if (!shared) return
    shared.setView('other')
    let alive = true
    const current = () => alive && shared.isCurrent()
    if (bot && shared.connectionOnline && (retry > 0 || !shared.synced || shared.conversationId !== bot.conversation_id || shared.data?.conversation?.conversation_id !== bot.conversation_id)) {
      setError(null)
      void shared.selectBot(bot).then(() => { if (current()) setError(null) }, (cause: unknown) => {
        if (current()) setError({ generation: shared.generation, botId, text: messageOf(cause, '读取上下文') })
      })
    }
    return () => { alive = false }
  }, [bot?.conversation_id, shared?.generation, shared?.connectionOnline, retry]))
  const data = shared && bot && shared.conversationId === bot.conversation_id && shared.data?.conversation?.conversation_id === bot.conversation_id ? shared.data : null
  const readError = error?.generation === shared?.generation && error?.botId === botId ? error.text : null
  if (!shared || !bot || !data) return <><Stack.Screen options={{ title: '上下文和协作' }} /><EmptyState icon={MessagesSquare}
    title={readError ?? (!shared || !shared.connectionOnline ? '上下文状态未知，连接后再读取' : !shared.synced ? '正在读取上下文' : !bot ? botCopy.notFound : '正在读取这个 Bot 的上下文')}
    action={shared?.connectionOnline && bot ? <Button variant="secondary" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button> : undefined} className="flex-1 justify-center" /></>
  const recordsNotice = recentRecordsNotice(shared.connectionOnline, shared.synced)
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-5 p-4 pb-10">
    <Stack.Screen options={{ title: '上下文和协作' }} />
    <View className="gap-1"><Text role="heading" className="text-xl font-medium">{bot.name}</Text><Text className="text-sm text-muted">当前 Bot 的共享记录和持久记忆。</Text></View>
    {recordsNotice ? <Text className="text-sm text-warning">{recordsNotice}</Text> : null}
    {readError ? <View className="gap-2"><Text className="text-danger">{readError}</Text><Button variant="secondary" className="self-start" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button></View> : null}
    <HistoryControls key={`${shared.generation}:${shared.conversationId}`} workspace={shared} />
    {data.scheduler?.remote?.memory_conflicts?.length ? <Fold label={remoteMemoryConflictLabel(data.scheduler.remote.memory_conflicts.length)}>{data.scheduler.remote.memory_conflicts.map((conflict) => <View key={conflict.history_id} className="gap-1"><Text>{memoryConflictLabel(conflict.reason)}</Text><Text selectable className="text-sm">{memoryConflictRecordLine(conflict)}</Text></View>)}</Fold> : null}
    <ContextRecords bot={bot} data={data} shared={shared} />
  </KeyboardAwareScrollView>
}

function ContextRecords({ bot, data, shared }: { bot: BotRecord; data: ConversationPayload; shared: NonNullable<ReturnType<typeof useLive>> }) {
  const nodes = shared.nodes
  const [historyQuery, setHistoryQuery] = useState('')
  const loadedMessages = historyQuery.trim() ? data.messages.filter((message) => message.text.toLocaleLowerCase().includes(historyQuery.trim().toLocaleLowerCase())) : data.messages.slice(-4)
  const remote = data.scheduler?.remote
  const owner = remote?.owner ?? data.conversation?.owner
  const scheduler = data.scheduler
  const jobs = scheduler?.jobs ?? []
  const open = jobs.filter((job) => schedulerStatus(job.state).group !== 'history')
  const history = jobs.filter((job) => schedulerStatus(job.state).group === 'history')
  const ownerNode = nodes.find((node) => node.device_id === owner)
  const connected = shared.connectionOnline && shared.synced
  const context = scheduler?.context
  const stage = context && contextStages[context.stage]
  const native = connected && remote?.reachable !== false ? context?.session_status : null
  const nativeStatus = nativeSessionObservation(native)
  const reach = !connected ? '状态未知，显示最近归属' : remote?.reachable === false ? '负责设备不可达，后台工作状态未知' : ownerNode?.revoked ? '设备已撤权' : ownerNode?.online === false ? '设备不可达' : ownerNode?.online ? '设备可达' : '设备可达性未知'
  const botNames = new Map(shared.bots.map((item) => [item.conversation_id, item]))
  const incoming = data.messages.filter((message) => message.role === 'bot' && message.sender)
  return <>
    <Card className="gap-3"><Text role="heading" className="font-medium">{contextCopy.roundSources}</Text><Text className="text-sm text-muted">{contextCopy.roundScope(bot.name)}</Text><Text className="text-sm text-muted">{contextCopy.syncedCiteNote}</Text>{!connected || remote?.reachable === false ? <Text role="status" className="text-sm text-warning">{contextCopy.unknownTarget}</Text> : null}{context ? <ScopeSources context={context} /> : <Text className="text-sm text-muted">{contextCopy.compileMissing}</Text>}{shared.pendingMessages.filter((item) => item.target.kind === 'bot_main' && item.target.bot_id === bot.bot_id).map((item) => <View key={item.message_id} className="gap-2"><Text numberOfLines={2} className="text-sm">{item.text}</Text><InputStatus pending={item} /></View>)}{jobs.filter((job) => job.receipt).map((job) => <Text key={job.trigger} className="text-sm text-muted">{steeringSupplementReceiptLine({ id: job.message_id ?? job.trigger, actualTurnId: job.receipt?.actual_turn_id })}</Text>)}</Card>
    <SettingsGroup title={contextCopy.botIdentity}>
      <SettingsRow icon={Bot} label={bot.name} description="共享聊天身份" href={`/b/${bot.bot_id}`} />
      <SettingsRow icon={Laptop} label={contextCopy.responsibleDevice} description={reach}><Text className="max-w-[50%] text-muted">{owner ? nodeName(owner, { nodes }) : '归属未知'}</Text></SettingsRow>
      <SettingsRow icon={MessagesSquare} label={contextCopy.nativeSession} description={`${nativeStatus.label}。${nativeStatus.detail}`} />
    </SettingsGroup>
    <SettingsGroup title={contextCopy.roundHeading}>
      <SettingsRow icon={MessagesSquare} label={!connected || remote?.reachable === false ? contextCopy.statusUnknown : stage?.label ?? '状态未提供'} description={!connected || remote?.reachable === false ? '显示最近读取的编译记录。' : stage?.detail ?? contextStageMissing} />
      <SettingsRow icon={ListChecks} label="共享事实已保存" description="聊天和工作来自共享记录，AI 会话缓存不替代聊天记录。" />
      {context ? <Fold label={contextCopy.roundDetails}>
        <Text>会话代次 {context.session_generation} · {providerNames[context.provider]} · {contextStages[context.stage].label}</Text>
        {context.invalidation_reason ? <Text>{contextGenerationInvalidated(context.invalidation_reason)}</Text> : null}
        <Text>{sessionConfigCarryoverCopy(Boolean(context.session_status?.pending_generation))}</Text>
        <Text className="text-sm text-muted">本轮编译时因预算省略的数量。内容仍在共享记录，可按需读取。</Text>
        {Object.entries(context.coverage).map(([key, count]) => typeof count === 'number' ? <Text key={key} className="text-sm">{contextCoverageLabels[key] ?? contextCopy.otherContent} · {count}</Text> : null)}
        {Object.entries(context.coverage.bot_indexes_omitted).map(([key, count]) => <Text key={`index:${key}`} className="text-sm">{contextIndexLabels[key] ?? contextCopy.otherIndex} · {count}</Text>)}
        <Text className="text-sm">{contextBytesLine(context.stable_bytes, context.dynamic_bytes)}</Text>
        <Text selectable className="font-mono text-sm">{contextStableFingerprintLine(context.stable_fingerprint)}</Text><Text selectable className="font-mono text-sm">{contextDynamicFingerprintLine(context.dynamic_fingerprint)}</Text>
      </Fold> : null}
    </SettingsGroup>
    <SettingsGroup title="共享摘要"><View className="gap-2 p-4"><Text nativeID="bot-history-search" className="text-sm">{contextCopy.searchLoadedHistory}</Text><Input accessibilityLabel={contextCopy.searchLoadedHistory} accessibilityLabelledBy="bot-history-search" value={historyQuery} onChangeText={setHistoryQuery} placeholder={contextCopy.searchPlaceholder} /><Text className="text-sm text-muted">{contextCopy.loadedMainMessages(bot.name, data.messages.length)}</Text></View>
      <SettingsRow icon={MessagesSquare} label="消息" description={`${data.messages.length} 条已加载消息`} href={`/b/${bot.bot_id}`} />
      <SettingsRow icon={ListChecks} label="工作" description={`${data.works.length} 项已加载工作`} />
      {data.works.map((work) => {
        const state = shownState(work, nodes)
        return <SettingsRow key={work.work_id} icon={ListChecks} label={work.title || '任务'} description={`${taskStale(state, connected) ? staleTaskLabel : taskLabel(state)}${work.finished_at_ms == null || work.dispatched_at_ms == null ? '' : ` · 用时 ${elapsedLabel(work.finished_at_ms - work.dispatched_at_ms)}`}`} href={`/b/${bot.bot_id}/work/${work.work_id}`} />
      })}
      <Fold label="最近消息摘要">{loadedMessages.length ? loadedMessages.map((message) => <View key={message.message_id} className="gap-1"><Text className="text-sm font-medium">{message.sender?.name ?? (message.role === 'user' ? '你' : 'Bot')} · {formatWhen(message.created_at_ms)}</Text><Text selectable>{message.text}</Text></View>) : <Text className="text-muted">当前记录没有聊天消息</Text>}</Fold>
    </SettingsGroup>
    <SettingsGroup title="持久记忆和定时任务">
      <View className="p-4"><MemorySummary key={bot.conversation_id} settings={data.bot_settings} context={context} memory={shared} /></View>
      <Fold label={`定时任务 · ${data.bot_settings.schedules.length}`}>{data.bot_settings.schedules.length ? data.bot_settings.schedules.map((schedule) => <View key={schedule.schedule_id} className="gap-1"><Text className="font-medium">{schedule.name} · {schedule.enabled ? '启用' : '已暂停'}</Text><Text className="text-sm text-muted">{scheduleFrequency(schedule)}{scheduleNextRunSuffix(schedule.next_run_at_ms)}</Text><Text selectable>{schedule.prompt}</Text></View>) : <Text className="text-muted">当前记录没有待执行定时任务</Text>}</Fold>
    </SettingsGroup>
    <SettingsGroup title={contextCopy.questionsAndChecks}>
      {data.questions.length ? data.questions.map((question) => <SettingsRow key={question.question_id} icon={CircleHelp} label={question.text} description={awaitsAnswer(question, shared.answered) ? contextCopy.waitingAnswer : question.closed ? '已失效' : '已回答'} href={`/b/${bot.bot_id}`} />) : <SettingsRow icon={CircleHelp} label="当前记录没有问题" />}
      {data.checks.map((check) => {
        const target = botNames.get(check.conversation_id)
        return <SettingsRow key={check.check_id} icon={CircleHelp} label="程序状态待确认" description={check.detail} href={target ? `/b/${target.bot_id}` : undefined} />
      })}
    </SettingsGroup>
    <SettingsGroup title={collaborationCopy.externalSessions}>
      {data.sessions.length ? data.sessions.map((session) => <View key={`${session.node}:${session.session_id}`} className="gap-2 p-4">
        <SettingsRow icon={providerIcons[session.agent]} label={providerNames[session.agent]} description={`${session.muted ? collaborationCopy.muted : collaborationCopy.watching} · ${!connected ? '设备可达性未知' : externalSessionLabels[externalSessionStatus(session, nodes)]}`} />
        <Text className="text-sm text-muted">{nodeName(session.node, { nodes })} · {session.cwd || collaborationCopy.unrecordedProject} · {formatWhen(session.created_at_ms)}</Text>
        {session.summary ? <Text selectable>{session.summary}</Text> : null}
        <Details label="归属记录详情"><Text selectable className="font-mono text-sm">{session.session_id}</Text><Text className="text-sm text-muted">这是外部会话的归属记录。设备可达不代表会话仍在运行，也不提供 Bot 自身会话的恢复状态。</Text></Details>
      </View>) : <SettingsRow icon={MessagesSquare} label="尚无外部会话归属记录" description="Bot 自身运行不会自动建立这类外部记录。" />}
    </SettingsGroup>
    <SettingsGroup title={contextCopy.backgroundWork}>
      <SettingsRow icon={CalendarClock} label={scheduler ? remote?.reachable === false || !connected ? '后台工作状态未知' : open.length ? openBackgroundWorkLabel(open.length) : '当前记录没有未结束的后台工作' : contextCopy.backgroundWorkUnprovided} description={collaborationCopy.recentStatusNote} />
      {open.map((job) => <JobObservation key={job.trigger} job={job} unknown={!connected || remote?.reachable === false} />)}
      {history.length ? <Fold label={collaborationCopy.backgroundHistory(history.length)}>{history.map((job) => <JobObservation key={job.trigger} job={job} unknown={false} />)}</Fold> : null}
      {scheduler?.unanswered.length ? <SettingsRow icon={CircleHelp} label={`${scheduler.unanswered.length} 条消息未等到回复`} description="回到对话查看和处理。" href={`/b/${bot.bot_id}`} /> : null}
    </SettingsGroup>
    <SettingsGroup title={collaborationCopy.botMessages}>
      {incoming.map((message) => {
        const sender = message.sender
        const target = sender && botNames.get(sender.conversation_id)
        return <MessageRecord key={`received:${message.message_id}`} icon={MessagesSquare} label={`收到 ${sender?.name ?? unnamedBot} 的消息`} text={message.text} time={message.created_at_ms} bot={target} />
      })}
      {data.sent.map((message) => <MessageRecord key={`sent:${message.message_id}`} icon={Send} label={`发给 ${botNames.get(message.to)?.name ?? unnamedBot}`} text={message.text} time={message.created_at_ms} bot={botNames.get(message.to)} sent />)}
      {data.sent_coverage.omitted ? <Text className="px-4 py-2 text-sm text-muted">{collaborationCopy.otherBotOmitted(data.sent_coverage.omitted)}</Text> : null}
      {!incoming.length && !data.sent.length ? <SettingsRow icon={MessagesSquare} label="当前记录没有 Bot 协作消息" /> : null}
    </SettingsGroup>
    <Text className="text-sm text-muted">这里显示当前已加载的记录，不包含完整 AI 会话或提示词。回答、停止和结算仍在原有对话与任务详情中进行。</Text>
  </>
}

function Fold({ label, children }: { label: string; children: ReactNode }) {
  return <View className="px-4 py-2"><Details label={label}>{children}</Details></View>
}

function JobObservation({ job, unknown }: { job: ManagerJob; unknown: boolean }) {
  return <View className="gap-1 px-4 py-3"><Text className="font-medium">{unknown ? '状态未知' : schedulerStatus(job.state).label}{job.pending_check ? ' · 需要确认' : ''}</Text>{job.hold_reason ? <Text className="text-sm text-muted">{queueHoldLabels[job.hold_reason]}</Text> : null}<Details label="后台工作详情"><Text selectable className="font-mono text-sm">{job.trigger}</Text>{job.failure ? <Text selectable className="text-danger">{job.failure.detail}</Text> : null}</Details></View>
}

function MessageRecord({ icon, label, text, time, bot, sent }: { icon: LucideIcon; label: string; text: string; time: number; bot?: BotRecord; sent?: boolean }) {
  return <View className="gap-2 p-4"><SettingsRow icon={icon} label={label} description={formatWhen(time)} href={bot ? `/b/${bot.bot_id}` : undefined} /><Text selectable>{text}</Text>{sent ? <Text className="text-sm text-muted">{collaborationCopy.sentOnly}</Text> : null}</View>
}
