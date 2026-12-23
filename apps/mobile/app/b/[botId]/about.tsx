import { SelectionItem } from '@/components/arc/selection'
import { HistoryControls } from '@/features/chat/history-controls'
import { Link, Stack, useLocalSearchParams } from 'expo-router'
import { AlarmClock, BookOpen, Bot, CalendarClock, Check, CirclePause, Cpu, FolderOpen, Inbox, Laptop, MessageSquareWarning, MessagesSquare, NotebookPen, Pause, Play, Repeat, ScrollText, Star, Trash2, WifiOff, type LucideIcon } from 'lucide-react-native'
import { useEffect, useState, type ReactNode } from 'react'
import { Alert, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { botCopy, botModelRows, folderLabels, projectChoices, projectKey, projectPlace, providerModelPreference, providerReasoningEffort, scheduleDetail, scheduleFrequency, scheduleNextRunCaption, scheduleNextRunPending, sortSchedules } from '@vibeface/client/workspace/bot-settings.ts'
import { contactCopy, quietScheduleRequest } from '@vibeface/client/chat/contact.ts'
import { asProvider, messageOf } from '@vibeface/client/lib/node.ts'
import type { BotProject, BotRecord } from '@vibeface/client/workspace/types.ts'
import { useAvatarPick } from '@vibeface/client/avatar/use-avatar-pick.ts'
import { AvatarPicker } from '@/components/avatar-picker'
import { cn } from '@/lib/utils'
import { ActionButton } from '@/components/action'
import { botMood, BotFace } from '@/components/bot-face'
import { Details, EmptyState, providerIcons, SettingsGroup, SettingsRow } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { deviceCopy } from '@vibeface/client/identity/copy.ts'
import { useWorkspace } from '@/data/context'
import { nodeName } from '@vibeface/client/workspace/labels.ts'
import { useLive } from '@/data/live'
import { MemorySummary } from '@/features/chat/memory-summary'
import { BotRequestDraft } from '@/features/chat/bot-request'
import { NotificationSettings } from '@/features/settings/notifications'

export default function BotAbout() {
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const shared = useLive()
  const bot = shared?.bots.find((item) => item.bot_id === botId)
  if (!shared) return <EmptyState icon={WifiOff} title="连接到节点后可查看 Bot 设置" className="flex-1 justify-center" />
  if (!bot) return <EmptyState icon={Bot} title={botCopy.notFound} className="flex-1 justify-center" />
  return <About bot={bot} shared={shared} />
}

function About({ bot, shared }: { bot: BotRecord; shared: NonNullable<ReturnType<typeof useLive>> }) {
  const workspace = useWorkspace()
  const { directory } = useDevice()
  const [request, setRequest] = useState<{ key: string; text: string } | null>(null)
  useEffect(() => setRequest(null), [bot.conversation_id, shared.generation])
  const look = useAvatarPick(bot, (version, avatar) => shared.setBotAvatar(bot.conversation_id, version, avatar), (error) => Alert.alert('没换成', messageOf(error)))
  const view = shared.conversationId === bot.conversation_id ? shared.data?.bot_settings : undefined
  const schedules = sortSchedules(view?.schedules ?? [])
  const empty = view && !bot.project && !bot.instructions.trim() && !schedules.length && !view.memory.length && !view.skills.length
  const lookup = { nodes: shared.nodes, directory }
  const choices = projectChoices(shared.nodes, (node, index) => nodeName(node.device_id, lookup, deviceCopy.unnamed(index)))
  const projectNow = bot.project ? projectKey(bot.project) : ''
  const owner = shared.conversationId === bot.conversation_id ? shared.data?.conversation?.owner : undefined
  const ownerNode = shared.nodes.find((node) => node.device_id === owner)
  const running = asProvider(ownerNode?.capabilities?.manager)
  const models = botModelRows(bot, running)
  const place = bot.project ? projectPlace(bot.project, owner, (id) => nodeName(id, lookup)) : ''
  const options: { key: string; project: BotProject | null; label: string }[] = [{ key: '', project: null, label: folderLabels.none },
    ...(bot.project && !choices.some((item) => item.key === projectNow) ? [{ key: projectNow, project: bot.project, label: place }] : []), ...choices]
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-6 p-6 pb-12">
    <Stack.Screen options={{ title: bot.name }} />
    <HistoryControls key={`${shared.generation}:${shared.conversationId}`} workspace={shared} sections={['skills', 'schedules', 'memory', 'memory_conflicts', 'memory_sync_conflicts']} />
    <View className="flex-row items-center gap-3">
      <BotFace bot={{ bot_id: bot.bot_id, avatar: look.avatar }} mood={botMood(bot, workspace, shared)} size={48} />
      <View className="min-w-0 flex-1 items-start gap-1">
        {shared.primary === bot.conversation_id
          ? <View accessible accessibilityHint={botCopy.primaryHint} className="flex-row items-center gap-1"><Icon as={Star} className="size-3.5 fill-muted text-muted" /><Text className="text-sm text-muted">主 Bot</Text></View>
          : <ActionButton variant="secondary" size="sm" icon={Star} accessibilityHint={botCopy.primaryHint} disabled={!shared.writable} action={() => shared.makePrimary(bot.conversation_id)}>{botCopy.makePrimary}</ActionButton>}
      </View>
    </View>
    <SettingsGroup><SettingsRow icon={MessagesSquare} label="上下文和协作" description="共享摘要、外部会话记录和后台工作" href={`/b/${bot.bot_id}/context`} />
      <SettingsRow icon={MessageSquareWarning} label="报告问题" href={{ pathname: '/report', params: { conversation: bot.conversation_id } }} /></SettingsGroup>
    {owner || models.length ? <SettingsGroup title="运行与模型">
      {owner ? <SettingsRow icon={Laptop} label={botCopy.runDevice} description={[nodeName(owner, lookup), ownerNode && !ownerNode.online ? '离线' : null].filter(Boolean).join(' · ')} /> : null}
      {models.length ? models.map(([provider, model]) => <SettingsRow key={provider} icon={providerIcons[provider]} label={providerModelPreference(provider)} description={model || '设备默认'} />) : <SettingsRow icon={Cpu} label="模型"><Text className="text-muted">设备默认</Text></SettingsRow>}
      {models.map(([provider]) => <SettingsRow key={`effort:${provider}`} icon={Cpu} label={providerReasoningEffort(provider)}><Text className="text-sm text-muted">{bot.reasoning_efforts?.[provider] ?? '设备默认'}</Text></SettingsRow>)}
    </SettingsGroup> : null}
    {empty ? <View className="flex-row items-center gap-2"><Icon as={Inbox} className="size-4 text-muted" /><Text className="text-sm text-muted">{botCopy.empty}</Text></View> : null}
    {bot.project || choices.length ? <Section icon={FolderOpen} title={folderLabels.project}>
      {shared.writable && choices.length ? <View accessibilityRole="radiogroup" className="overflow-hidden rounded-panel border border-border">
        {options.map((item, index) => {
          const selected = item.key === projectNow
          return <SelectionItem key={item.key || 'none'} accessibilityRole="radio" accessibilityState={{ checked: selected }} className={cn('min-h-12 flex-row items-center gap-3 px-4 py-2 active:bg-surface-muted', index > 0 && 'border-t border-border')}
            onPress={() => { if (!selected) void shared.setBotProject(bot.conversation_id, item.project).catch((error: unknown) => Alert.alert('没换成', messageOf(error))) }}>
            <Text numberOfLines={1} className="min-w-0 flex-1">{item.label}</Text>
            {selected ? <Icon as={Check} className="size-4" /> : null}
          </SelectionItem>
        })}
      </View> : <Text selectable>{place}</Text>}
    </Section> : null}
    <Details label={botCopy.changeLook}>
      <AvatarPicker botId={bot.bot_id} avatar={look.avatar} face={look.face} disabled={!shared.writable} busy={look.pending} pick={look.pick} />
    </Details>
    <Section icon={ScrollText} title={botCopy.instructionsTitle}><Text selectable>{bot.instructions.trim() || botCopy.noInstructions}</Text><Button variant="secondary" className="self-start" onPress={() => setRequest({ key: 'profile', text: botCopy.rewriteInstructions(bot.instructions) })}><Text>{botCopy.adjustInstructions}</Text></Button></Section>
    <SettingsGroup title={botCopy.outreach}><NotificationSettings botId={bot.bot_id} /></SettingsGroup>
    {request ? <Section icon={ScrollText} title={botCopy.requestDraft}><BotRequestDraft key={`${shared.generation}:${bot.conversation_id}:${request.key}`} bot={bot} initialText={request.text} onClose={() => setRequest(null)} /></Section> : null}
    {schedules.length ? <Section icon={CalendarClock} title="定时任务" count={schedules.length}>
      <Text className="text-sm text-muted">{contactCopy.pause}</Text>
      {!shared.connectionOnline || shared.dataOrigin === 'cache' ? <Text role="status" className="text-sm text-muted">{botCopy.cachedScheduleNote}</Text> : null}
      {schedules.map((schedule) => {
        const cause = [...shared.data?.changes ?? []].reverse().find(record => record.change.kind === 'schedule' && record.change.schedule_id === schedule.schedule_id && record.cause)?.cause
        const sourceBot = cause ? shared.bots.find(item => item.conversation_id === cause.conversation_id) : undefined
        return <View key={schedule.schedule_id} className="flex-row items-start gap-3">
        <Icon as={schedule.every_minutes === undefined ? AlarmClock : Repeat} className="mt-0.5 size-4 text-muted" />
        <View className="min-w-0 flex-1 gap-0.5">
          <Text className="font-medium">{schedule.name}</Text>
          <View className="flex-row flex-wrap items-center gap-x-2">
            {!schedule.enabled ? <View className="flex-row items-center gap-1"><Icon as={CirclePause} className="size-4 text-muted" /><Text className="text-sm text-muted">已暂停</Text></View>
              : schedule.next_run_at_ms !== null ? <Text className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{scheduleNextRunCaption(schedule.next_run_at_ms)}</Text> : <Text className="text-sm text-muted">{scheduleNextRunPending}</Text>}
            <Text className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{scheduleFrequency(schedule)}</Text>
          </View>
          <Text numberOfLines={2} className="text-sm text-muted">{scheduleDetail(schedule) || schedule.prompt}</Text>
          <Text className="text-sm text-muted">{botCopy.savedScheduleTrigger}{schedule.every_minutes === undefined ? contactCopy.once : contactCopy.recurring}</Text>
          {cause && sourceBot ? <Link href={{ pathname: '/b/[botId]', params: { botId: sourceBot.bot_id, message: cause.message_id } }} asChild><Button variant="ghost" className="self-start"><Text>{botCopy.viewOriginal}</Text></Button></Link> : null}
          <View className="flex-row flex-wrap gap-2 pt-1">
            <ActionButton variant="secondary" size="sm" icon={schedule.enabled ? Pause : Play} disabled={!shared.writable} action={() => shared.controlSchedule(schedule.schedule_id, schedule.enabled ? 'pause' : 'resume')}>{schedule.enabled ? botCopy.pauseSchedule : botCopy.resumeSchedule}</ActionButton>
            <Button variant="secondary" size="sm" disabled={!shared.writable} onPress={() => Alert.alert(`删除「${schedule.name}」？`, undefined, [
              { text: '取消', style: 'cancel' },
              { text: '删除', style: 'destructive', onPress: () => void shared.controlSchedule(schedule.schedule_id, 'delete').catch((error: unknown) => Alert.alert('删除失败', messageOf(error))) },
            ])}>
              <Icon as={Trash2} /><Text>删除</Text>
            </Button>
            {schedule.every_minutes !== undefined ? <Button variant="secondary" size="sm" onPress={() => setRequest({ key: `schedule:${schedule.schedule_id}`, text: quietScheduleRequest(schedule) })}><Text>{botCopy.quietContact}</Text></Button> : null}
          </View>
        </View>
      </View>})}
    </Section> : null}
    {view ? <Section icon={NotebookPen} title="持久记忆" count={view.memory.length}>
      <MemorySummary key={bot.conversation_id} settings={view} context={shared.data?.scheduler?.context} memory={shared} />
    </Section> : null}
    {view?.skills.length ? <Section icon={BookOpen} title={botCopy.skills(bot.skills, view.skills.length)}>
      {view.skills.map((skill) => <View key={skill.skill_id} className="gap-0.5">
        <Text className="font-medium">{skill.name}</Text>
        {skill.description ? <Text className="text-sm text-muted">{skill.description}</Text> : null}
      </View>)}
    </Section> : null}
  </KeyboardAwareScrollView>
}

function Section({ icon, title, count, children }: { icon: LucideIcon; title: string; count?: number; children: ReactNode }) {
  return <View className="gap-3">
    <View className="flex-row items-center gap-2">
      <Icon as={icon} />
      <Text role="heading" className="text-lg font-medium">{title}</Text>
      {count ? <Text className="text-sm text-muted" style={{ fontVariant: ['tabular-nums'] }}>{count}</Text> : null}
    </View>
    {children}
  </View>
}
