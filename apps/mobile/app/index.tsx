import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Icon } from '@/components/arc/icon'
import { AlertPanel, Card, Empty } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { MobileBotForm, type MobileBotFormValues } from '@/features/bots/bot-form'
import { listTime } from '@/lib/time'
import { resolveTargetNode } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import { router, useFocusEffect } from 'expo-router'
import { Bot, ChevronRight, KeyRound, ListChecks, Plus, RefreshCw } from 'lucide-react-native'
import { useCallback, useState } from 'react'
import { Pressable, ScrollView, View } from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

export default function BotsHomeScreen() {
  const { state, store } = useBots()
  const [creating, setCreating] = useState(false)

  useFocusEffect(
    useCallback(() => {
      if (state.connected) {
        void store.refreshAll({ background: store.getState().bots.length > 0 })
      }
    }, [state.connected, store]),
  )

  async function handleCreate(values: MobileBotFormValues) {
    const created = await store.createBot({
      name: values.name,
      instructions: values.instructions,
      memory: values.memory,
      project: values.project,
      agent: values.agent,
      model: values.model || null,
      target_node: values.target_node,
      cwd: values.cwd,
    })
    if (created) {
      setCreating(false)
      router.push({ pathname: '/bot/[botId]', params: { botId: created.bot_id } } as never)
    }
  }

  const now = Date.now()

  return (
    <SafeAreaView edges={['left', 'right']} style={{ flex: 1 }}>
      <ScrollView
        contentInsetAdjustmentBehavior="automatic"
        className="flex-1 px-4"
        contentContainerClassName="gap-4 pb-10 pt-3"
        keyboardShouldPersistTaps="handled"
      >
        <View className="gap-1">
          <Text role="heading" className="text-2xl font-medium text-foreground">
            今天要推进什么？
          </Text>
          <Text className="text-sm text-secondary">
            在这里继续跨设备 Bot，或把重型工作交给工单执行。
          </Text>
        </View>

        <View className="flex-row items-center justify-between gap-2">
          <View className="min-w-0 flex-1">
            <Text className="text-xs text-secondary">
              {state.connected ? '长期 Bot · 跨设备同步历史与记忆' : '离线 · 连上设备后自动读取'}
            </Text>
          </View>
          <View className="flex-row items-center gap-1">
            <Button
              variant="ghost"
              size="sm"
              accessibilityLabel="刷新 Bot 列表"
              onPress={() => void store.refreshAll()}
              disabled={state.listLoading || !state.connected}
            >
              <Icon as={RefreshCw} className="size-4 text-secondary" />
            </Button>
            <Button
              size="sm"
              onPress={() => {
                store.resetCreateError()
                setCreating((v) => !v)
              }}
              disabled={!state.connected}
            >
              <Icon as={Plus} className="size-4 text-background" />
              <Text>{creating ? '收起' : '新建 Bot'}</Text>
            </Button>
          </View>
        </View>

        <Card className="gap-3">
          <View className="flex-row items-center justify-between gap-2">
            <Text className="text-sm font-medium text-foreground">工作台</Text>
            <Text className={`text-xs font-medium ${state.connected ? 'text-success' : 'text-warning'}`}>
              {state.connected ? '已连接' : '等待连接'}
            </Text>
          </View>
          <View className="flex-row gap-2">
            <Button
              variant="secondary"
              size="sm"
              className="min-w-0 flex-1"
              onPress={() => {
                store.resetCreateError()
                setCreating(true)
              }}
              disabled={!state.connected}
            >
              <Icon as={Plus} className="size-4 text-foreground" />
              <Text>新建 Bot</Text>
            </Button>
            <Button
              variant="secondary"
              size="sm"
              className="min-w-0 flex-1"
              onPress={() => router.push('/tickets' as never)}
            >
              <Icon as={ListChecks} className="size-4 text-foreground" />
              <Text>派发工单</Text>
            </Button>
          </View>
          <View className="flex-row gap-3 border-t border-subtle pt-3">
            <View className="min-w-0 flex-1">
              <Text className="text-xl font-medium text-foreground">{state.bots.length}</Text>
              <Text className="text-xs text-secondary">长期 Bot</Text>
            </View>
            <View className="min-w-0 flex-1">
              <Text className="text-xl font-medium text-foreground">
                {Object.values(state.threads).filter((entry) => entry.thread?.pending).length}
              </Text>
              <Text className="text-xs text-secondary">待回复</Text>
            </View>
            <View className="min-w-0 flex-1">
              <Text className="text-xl font-medium text-foreground">
                {state.nodes.filter((node) => node.online).length}
              </Text>
              <Text className="text-xs text-secondary">在线设备</Text>
            </View>
          </View>
        </Card>

        {!state.connected ? (
          <AlertPanel>
            <Text className="text-sm font-medium text-warning">当前未连接到设备</Text>
            <Text className="text-xs text-secondary">连接恢复后会自动加载当前设备组的共享 Bot。</Text>
          </AlertPanel>
        ) : null}

        {state.listError ? (
          <AlertPanel>
            <Text className="text-sm text-danger">{state.listError}</Text>
            <Button variant="secondary" size="sm" onPress={() => void store.refreshBots()}>
              <Text>重试</Text>
            </Button>
          </AlertPanel>
        ) : null}

        {creating ? (
          <MobileBotForm
            key={state.networkId ?? 'offline'}
            mode="create"
            nodes={state.nodes}
            pendingRequest={state.createState.pendingRequest}
            busy={state.createState.busy}
            error={state.createState.error}
            uncertain={state.createState.uncertain}
            onSubmit={handleCreate}
            onCancel={() => setCreating(false)}
            onRefresh={() => void store.reconcileCreate()}
          />
        ) : null}

        {state.listLoading && state.bots.length === 0 ? (
          <View className="gap-3">
            <Skeleton className="h-20 rounded-panel" />
            <Skeleton className="h-20 rounded-panel" />
          </View>
        ) : state.bots.length === 0 && !creating ? (
          <Empty
            title="还没有长期 Bot"
            glyph={<Icon as={Bot} className="size-6 text-muted" />}
            action={
              <>
                <Button size="sm" onPress={() => setCreating(true)} disabled={!state.connected}>
                  <Text>新建 Bot</Text>
                </Button>
                <Button variant="secondary" size="sm" onPress={() => router.push('/tickets' as never)}>
                  <Text>工单中心</Text>
                </Button>
              </>
            }
          />
        ) : (
          <View className="gap-3">
            {state.bots.map((bot) => {
              const target = resolveTargetNode(bot.target_node, state.nodes)
              const botThread = state.threads[bot.bot_id]?.thread
              const hasDraft = Boolean(state.composers[bot.bot_id]?.text.trim())
              return (
                <Pressable
                  key={bot.bot_id}
                  accessibilityRole="button"
                  onPress={() => {
                    void store.selectBot(bot.bot_id)
                    router.push({ pathname: '/bot/[botId]', params: { botId: bot.bot_id } } as never)
                  }}
                >
                  <Card>
                    <View className="flex-row items-center justify-between gap-2">
                      <Text numberOfLines={1} className="min-w-0 flex-1 text-base font-medium text-foreground">
                        {bot.name}
                      </Text>
                      <Text className="text-xs text-muted">{listTime(bot.updated_at_ms, now)}</Text>
                    </View>
                    <View className="flex-row flex-wrap items-center gap-2">
                      <Text numberOfLines={1} className="min-w-0 flex-1 text-xs text-secondary">
                        {[
                          bot.project || null,
                          bot.agent,
                          target.kind === 'matched' ? target.label : null,
                        ]
                          .filter(Boolean)
                          .join(' · ')}
                      </Text>
                      {botThread?.pending ? (
                        <Text className="text-xs font-medium text-info">等待回复</Text>
                      ) : null}
                      {hasDraft ? <Text className="text-xs text-muted">有草稿</Text> : null}
                    </View>
                  </Card>
                </Pressable>
              )
            })}
          </View>
        )}

        <View className="border-t border-subtle pt-4">
          <Pressable
            accessibilityRole="button"
            onPress={() => router.push('/chat' as never)}
            className="min-h-14 flex-row items-center gap-3 rounded-panel border border-border bg-surface px-4 py-3 active:bg-surface-muted"
          >
            <Icon as={KeyRound} className="size-5 text-secondary" />
            <View className="min-w-0 flex-1">
              <Text className="text-sm font-medium text-foreground">本地助手（仅本机）</Text>
              <Text className="text-xs text-muted">
                独立本机模式，不同步历史，不保存模型密钥
              </Text>
            </View>
            <Icon as={ChevronRight} className="size-4 text-muted" />
          </Pressable>
        </View>
      </ScrollView>
    </SafeAreaView>
  )
}
