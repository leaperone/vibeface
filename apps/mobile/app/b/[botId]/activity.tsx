import { Stack, useFocusEffect, useLocalSearchParams } from 'expo-router'
import { ListChecks, LoaderCircle } from 'lucide-react-native'
import { useCallback, useRef, useState } from 'react'
import { View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { taskLabel } from '@vibeface/client/workspace/labels.ts'
import { EmptyState } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useLive } from '@/data/live'
import { useChatActivity, type Row } from '@/features/chat/work'

/** Everything about a bot's chat besides its messages: what needs the person, inputs on their way, each request with what it started, the other tasks, changes and runtimes. */
export default function BotActivity() {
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
        if (current()) setError({ generation: shared.generation, botId, text: messageOf(cause, '读取动态') })
      })
    }
    return () => { alive = false }
  }, [bot?.conversation_id, shared?.generation, shared?.connectionOnline, retry]))
  const activity = useChatActivity(bot?.conversation_id ?? '', botId)
  const loaded = shared && bot && shared.conversationId === bot.conversation_id && shared.data?.conversation?.conversation_id === bot.conversation_id
  const readError = error?.generation === shared?.generation && error?.botId === botId ? error.text : null
  const title = <Stack.Screen options={{ title: '动态' }} />
  if (!loaded || !activity) return <>{title}<EmptyState icon={ListChecks}
    title={readError ?? (!shared || !shared.connectionOnline ? '连接后再读取' : !bot ? '找不到这个 Bot' : '正在读取')}
    action={shared?.connectionOnline && bot ? <Button variant="secondary" onPress={() => setRetry((value) => value + 1)}><Text>重新读取</Text></Button> : undefined} className="flex-1 justify-center" /></>
  const section = (name: string, data: Row[]) => ({ key: name, title: name, data, active: false })
  const sections = [
    section('要处理', activity.todo), section('发送中', activity.sending),
    ...activity.runs.map((run) => ({ key: `run:${run.key}`, title: run.text, data: run.rows, active: run.active })),
    section('任务', activity.tasks), section('最近改动', activity.changes), section('运行信息', activity.runtime),
  ].filter(({ data }) => data.length)
  if (!sections.length) return <>{title}<EmptyState icon={ListChecks} title="暂无动态" className="flex-1 justify-center" /></>
  // ponytail: plain ScrollView; a virtualized list would unmount a half-typed note in a card scrolled far away.
  return <KeyboardAwareScrollView bottomOffset={24} keyboardShouldPersistTaps="handled" contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-8 p-4 pb-10">
    {title}
    {sections.map(({ key, title: heading, data, active }) => <View key={key} className="gap-3">
      <View className="flex-row items-center gap-2">
        <Text role="heading" numberOfLines={1} className="shrink text-sm font-medium text-muted">{heading}</Text>
        {active ? <Icon as={LoaderCircle} accessibilityLabel={taskLabel('running')} className="size-4 text-muted" /> : null}
      </View>
      {data.map((row) => <View key={row.key}>{row.node}</View>)}
    </View>)}
  </KeyboardAwareScrollView>
}
