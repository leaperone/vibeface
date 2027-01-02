import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { BotFace, ScreenFaces } from '@/components/bot-face'
import { ConnectionMenu, OfflineBar } from '@/components/connection-pill'
import { useWorkspace } from '@/data/context'
import { usePhoneBots } from '@/features/bots/phone-context'
import { RecoveryBanner } from '@/features/recovery/recovery'
import { listTime } from '@/lib/time'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { router, Stack, useFocusEffect } from 'expo-router'
import { Plus } from 'lucide-react-native'
import { useCallback, useState } from 'react'
import { Alert, FlatList, Pressable, View, type ListViewToken } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function BotsHomeScreen() {
  const { state, store } = useBots()
  const phone = usePhoneBots()
  const available = phone?.history.list(state.bots) ?? state.bots
  const bots = available.map(bot => {
    const id = bot.bot_id
    const thread = state.threads[id]?.thread
    const timestamp = phone?.history.lastActivity(id) ?? 0
    return { ...bot, activity: Math.max(bot.updated_at_ms, timestamp, thread?.messages.at(-1)?.created_at_ms ?? 0) }
  }).sort((a, b) => b.activity - a.activity)
  const { connection } = useWorkspace()
  const [visible, setVisible] = useState(new Set<string>())
  const onViewableItemsChanged = useCallback(({ viewableItems }: { viewableItems: ListViewToken[] }) => {
    setVisible(new Set(viewableItems.map(item => item.key)))
  }, [])

  useFocusEffect(useCallback(() => {
    const current = store.getState()
    if (current.connected && !current.listLoading) void store.refreshAll({ background: current.bots.length > 0 })
  }, [store]))

  function newBot() {
    if (!state.connected) {
      Alert.alert('暂时无法新建 Bot', '连上设备后再试。')
      return
    }
    store.resetCreateError()
    router.push('/new-bot')
  }

  const now = Date.now()
  return (
    <SafeAreaView edges={['left', 'right']} style={{ flex: 1 }}>
      <Stack.Screen options={{
        headerLeft: () => <ConnectionMenu connection={connection} />,
        headerRight: () => (
          <Button variant="ghost" iconOnly accessibilityLabel="新建 Bot" onPress={newBot}>
            <Icon as={Plus} className="size-5" />
          </Button>
        ),
      }} />
      <ScreenFaces>
        <FlatList
          data={bots}
          keyExtractor={bot => bot.bot_id}
          onViewableItemsChanged={onViewableItemsChanged}
          contentInsetAdjustmentBehavior="automatic"
          contentContainerClassName="w-full max-w-3xl self-center px-2 pb-8"
          refreshing={state.listLoading && state.bots.length > 0}
          onRefresh={state.connected ? () => void store.refreshAll() : undefined}
          ListHeaderComponent={<>
            <RecoveryBanner className="mx-3 my-2" />
            {!state.connected ? <OfflineBar className="mx-3 my-2" /> : null}
            {state.listError ? (
              <View className="flex-row items-center gap-2 px-4 py-2">
                <Text role="alert" className="min-w-0 flex-1 text-sm text-danger">{state.listError}</Text>
                <Button variant="secondary" size="sm" disabled={!state.connected || state.listLoading} onPress={() => void store.refreshBots()}>
                  <Text>重试</Text>
                </Button>
              </View>
            ) : null}
          </>}
          ListEmptyComponent={state.listLoading ? (
            <View accessibilityLabel="正在读取消息" className="gap-4 px-4 py-3">
              {[0, 1, 2].map(key => (
                <View key={key} className="flex-row items-center gap-3">
                  <Skeleton className="size-11 rounded-pill" />
                  <View className="flex-1 gap-2"><Skeleton className="h-4 w-1/3" /><Skeleton className="h-3 w-2/3" /></View>
                </View>
              ))}
            </View>
          ) : state.connected && !state.listError ? (
            <View className="items-center gap-3 px-5 py-8">
              <BotFace bot={{ bot_id: 'welcome', avatar: null }} mood="idle" size={72} />
              <Text role="heading" className="text-lg font-medium">还没有 Bot</Text>
              <Text className="text-center text-sm text-secondary">创建一个 Bot，选择由节点或手机 API 回复。</Text>
              <Button onPress={newBot}><Icon as={Plus} /><Text>新建 Bot</Text></Button>
            </View>
          ) : !state.connected && phone ? (
            <View className="items-center gap-2 px-5 py-8">
              <Text className="text-center text-secondary">这台设备还没有保存过 Bot。连上节点后会自动同步。</Text>
            </View>
          ) : undefined}
          ItemSeparatorComponent={() => <View className="ms-[72px] h-px bg-border-subtle" />}
          renderItem={({ item: bot }) => {
            const id = bot.bot_id
            const thread = state.threads[id]?.thread
            const local = phone?.history.view(id, thread)
            const last = (local?.messages ?? thread?.messages)?.at(-1)
            const stale = thread && bot.updated_at_ms > Math.max(thread.bot?.updated_at_ms ?? 0, last?.created_at_ms ?? 0)
            const thinking = !stale && state.connected && state.selectedBotId === id && thread?.pending
            const draft = state.composers[id]
            const preview = local?.busy ? '正在思考…'
              : draft?.uncertain ? '发送结果待确认'
              : draft?.sending ? '正在发送…'
              : local?.draft.trim() ? '草稿：' + local.draft.trim()
              : draft?.intent === 'ticket' && draft.text.trim() ? '工单草稿：' + draft.text.trim()
              : local?.ticketDraft?.trim() ? '工单草稿：' + local.ticketDraft.trim()
              : !local && draft?.text.trim() ? '草稿：' + draft.text.trim()
              : stale && !local?.pending ? '轻点查看最新对话'
              : thinking ? '正在思考…'
              : last ? (last.role === 'user' ? '你：' : '') + last.content
              : thread ? '还没有消息' : bot.project || '轻点继续对话'
            return (
              <Pressable accessibilityRole="button" onPress={() => router.push({ pathname: '/bot/[botId]', params: { botId: id } })}
                className="min-h-16 flex-row items-center gap-3 rounded-control px-3 py-3 active:bg-surface-muted">
                <BotFace bot={{ bot_id: id, avatar: null }} mood={thinking ? 'thinking' : 'idle'} size={48} still={!visible.has(id)} />
                <View className="min-w-0 flex-1 gap-1">
                  <View className="flex-row items-center gap-2">
                    <Text numberOfLines={1} className="min-w-0 flex-1 font-medium">{bot.name}</Text>
                    {local?.unsaved || local?.pending ? (
                      <Text className="text-xs text-secondary">{local.unsaved ? '待保存' : local.syncing ? '同步中' : '待同步'}</Text>
                    ) : null}
                    <Text className="text-xs text-muted">{listTime(bot.activity ?? bot.updated_at_ms, now)}</Text>
                  </View>
                  <Text numberOfLines={1} className="text-sm text-secondary">{preview}</Text>
                </View>
              </Pressable>
            )
          }}
        />
      </ScreenFaces>
    </SafeAreaView>
  )
}
