import { Link, Stack, useFocusEffect, useLocalSearchParams, type Href } from 'expo-router'
import { ChevronRight, CircleCheck, CircleQuestionMark, CircleStop, CircleX, ListChecks, LoaderCircle, MessageSquare, Paperclip } from 'lucide-react-native'
import { useCallback, useRef, useState } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { botCopy } from '@vibeface/client/workspace/bot-settings.ts'
import { conversationCopy, taskLabel } from '@vibeface/client/workspace/labels.ts'
import { byTaskUrgency, taskNeedsPerson, workspaceTaskStateDescriptor } from '@vibeface/client/workspace/presentation.ts'
import { EmptyState } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { useLive } from '@/data/live'
import { useChatActivity, type Row } from '@/features/chat/work'
import { localWorkspaceHistory } from '@/platform/native-workspace-history-cache'
import { touchRow } from '@/lib/layout'
import { cn } from '@/lib/utils'

/** An ended run's outcome, marked as its task cards mark theirs. */
const outcomeMark = (result: string) => result === 'completed' ? { icon: CircleCheck, className: 'text-success' }
  : ['failed', 'rejected', 'dispatch_rejected'].includes(result) ? { icon: CircleX, className: 'text-danger' }
  : { icon: result === 'interrupted' ? CircleStop : CircleQuestionMark, className: 'text-muted' }

/** A task conversation as one plain row, like the other lines on this page; `reason`: why it waits on the person. */
function TaskLine({ href, title, meta, warning = false, reason }: { href: Href; title: string; meta: string; warning?: boolean; reason?: string }) {
  return <Link href={href} asChild>
    <Pressable accessibilityRole="link" className={cn(touchRow, '-mx-2 flex-row items-start gap-2 rounded-control px-2 py-2 active:bg-surface-muted')}>
      <View className="min-w-0 flex-1">
        <Text numberOfLines={2} className="text-sm font-medium text-foreground">{title}</Text>
        <Text className={cn('text-sm', warning ? 'text-warning' : 'text-muted')}>{meta}</Text>
        {reason ? <Text className="text-sm text-warning">{reason}</Text> : null}
      </View>
      <Icon as={ChevronRight} className="mt-0.5 size-4 text-muted" />
    </Pressable>
  </Link>
}

/** Everything about a bot's chat besides its messages: what needs the person, inputs on their way, the other tasks, each request with what it started, changes and runtimes. */
export default function BotActivity() {
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const shared = useLive()
  const workspace = useWorkspace()
  const bot = shared?.bots.find((item) => item.bot_id === botId)
  const [error, setError] = useState<{ generation: number; botId: string; text: string } | null>(null)
  const [retry, setRetry] = useState(0)
  // The ended runs the person opened, by request.
  const [unfolded, setUnfolded] = useState<ReadonlySet<string>>(new Set())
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
        if (current()) setError({ generation: shared.generation, botId, text: messageOf(cause, '读取动态') })
      })
    }
    return () => { alive = false }
  }, [bot?.conversation_id, shared?.generation, shared?.connectionOnline, retry]))
  const activity = useChatActivity(bot?.conversation_id ?? '', botId)
  const loaded = shared && bot && shared.conversationId === bot.conversation_id && shared.data?.conversation?.conversation_id === bot.conversation_id
  const readError = error?.generation === shared?.generation && error?.botId === botId ? error.text : null
  const title = <Stack.Screen options={{ title: '动态' }} />
  // Offline, the task conversations this phone saved stay reachable, read-only.
  const saved = shared ? [] : localWorkspaceHistory.all({ networkId: workspace.networkId ?? '', deviceId: workspace.deviceId ?? '' }).filter((record) => record.target.kind === 'task' && record.botIds.includes(botId))
  if (saved.length) return <ScrollView contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-3 p-4 pb-10">
    {title}
    <Text role="heading" numberOfLines={1} className="text-sm font-medium text-muted">任务对话</Text>
    {saved.map((record) => <TaskLine key={record.target.id} href={`/task/${record.target.id}`} title={record.title} meta="本地记录 · 只读" />)}
  </ScrollView>
  if (!loaded || !activity) return <>{title}<EmptyState icon={ListChecks}
    title={readError ?? (!shared || !shared.connectionOnline ? '连接后再读取' : !bot ? botCopy.notFound : '正在读取')}
    action={shared?.connectionOnline && bot ? <Button variant="secondary" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button> : undefined} className="flex-1 justify-center" /></>
  const section = (name: string, data: Row[]) => ({ key: name, title: name, data, run: null })
  // Tasks no request of the person started come before the requests, so one still running is not buried under past ones.
  const sections = [
    section('要处理', activity.todo), section('发送中', activity.sending), section('任务', activity.tasks),
    ...activity.runs.map((run) => ({ key: `run:${run.key}`, title: run.text, data: run.rows, run })),
    section('任务对话', byTaskUrgency((shared.workspaceState?.tasks ?? []).filter((task) => task.owner_bot === botId)).map((task) => ({ key: task.task_id, node: <TaskLine href={`/task/${task.task_id}`} title={task.title}
      meta={workspaceTaskStateDescriptor[task.state].label} warning={taskNeedsPerson(task)} reason={task.waiting_reason} /> }))),
    section(conversationCopy.recentChanges, activity.changes), section(conversationCopy.runtimeInfo, activity.runtime),
  ].filter(({ data }) => data.length)
  if (!sections.length) return <>{title}<EmptyState icon={ListChecks} title="暂无动态" className="flex-1 justify-center" /></>
  // ponytail: plain ScrollView; a virtualized list would unmount a half-typed note in a card scrolled far away.
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-8 p-4 pb-10">
    {title}
    {sections.map(({ key, title: heading, data, run }) => {
      const folded = Boolean(run?.ended && !unfolded.has(run.key))
      const mark = run?.result ? outcomeMark(run.result) : null
      return <View key={key} className="gap-3">
        {run ? <View className="flex-row items-center gap-2">
          {/* The request reads as the person's own message: its icon and full color, unlike the gray section names. */}
          <Link href={{ pathname: '/b/[botId]', params: { botId, message: run.key } }} asChild>
            <Pressable accessibilityRole="link" className={cn(touchRow, 'min-w-0 shrink flex-row items-center gap-2 active:opacity-60')}>
              <Icon as={run.files ? Paperclip : MessageSquare} className="size-4 text-muted" />
              <Text role="heading" numberOfLines={2} className="shrink text-sm font-medium text-foreground">{heading}</Text>
            </Pressable>
          </Link>
          {/* The web's info color; it stays still, as every loader in this app does, since nothing here honors reduced motion. */}
          {run.active ? <Icon as={LoaderCircle} accessibilityLabel={taskLabel('running')} className="size-4 text-info" /> : null}
          {mark && run.result ? <Icon as={mark.icon} accessibilityLabel={taskLabel(run.result)} className={cn('size-4', mark.className)} /> : null}
          {run.ended ? <Button variant="ghost" iconOnly className="ml-auto" accessibilityLabel={folded ? '展开' : '收起'} accessibilityState={{ expanded: !folded }}
            onPress={() => setUnfolded((current) => { const next = new Set(current); if (folded) next.add(run.key); else next.delete(run.key); return next })}>
            <Icon as={ChevronRight} className={cn('size-4 text-muted', !folded && 'rotate-90')} />
          </Button> : null}
        </View> : <Text role="heading" numberOfLines={1} className="text-sm font-medium text-muted">{heading}</Text>}
        {folded ? null : data.map((row) => <View key={row.key}>{row.node}</View>)}
      </View>
    })}
  </KeyboardAwareScrollView>
}
