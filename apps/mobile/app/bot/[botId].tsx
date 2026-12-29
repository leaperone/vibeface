import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { AlertPanel } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { BotFace, ScreenFaces } from '@/components/bot-face'
import { OfflineBar } from '@/components/connection-pill'
import { MobileBotForm, type MobileBotFormValues } from '@/features/bots/bot-form'
import { MobileProposalCard } from '@/features/bots/proposal-card'
import { listTime } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { Mood } from '@vibeface/client/avatar/face.ts'
import { moodOf } from '@vibeface/client/avatar/mood.ts'
import type { TicketDraft } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import {
  emptyComposerState,
  emptyProposalDecisionState,
  emptyThreadState,
} from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Stack, useFocusEffect, useLocalSearchParams, useRouter } from 'expo-router'
import {
  ArrowDown,
  ArrowUp,
  CircleX,
  ListChecks,
  LoaderCircle,
  ScrollText,
  Settings,
  X,
} from 'lucide-react-native'
import { useCallback, useEffect, useRef, useState, type ComponentRef } from 'react'
import {
  KeyboardAvoidingView,
  Platform,
  Pressable,
  RefreshControl,
  ScrollView,
  View,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
} from 'react-native'
import { SafeAreaView, useSafeAreaFrame } from 'react-native-safe-area-context'

const NEAR_BOTTOM_THRESHOLD_PX = 96

const QUICK_PROMPTS = {
  project: [
    '只读排查这个项目的关键流程，给出问题和依据，先别改代码',
    '整理这个项目最近的改动，写成可复制的发布说明',
  ],
  general: [
    '帮我梳理接下来的工作重点，列出待办和优先级',
    '把我提供的会议记录整理成决定和待办',
  ],
} as const

export default function BotThreadScreen() {
  const router = useRouter()
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const { ready } = useDevice()
  const { state, store } = useBots()
  const [editing, setEditing] = useState(false)
  const [composerFocused, setComposerFocused] = useState(false)

  const ios = Platform.OS === 'ios'
  const frameWidth = useSafeAreaFrame().width
  const titleWidth = ios ? Math.max(100, frameWidth - 240) : undefined

  // Long chat scroll management state & refs.
  const scrollRef = useRef<ComponentRef<typeof ScrollView> | null>(null)
  const layoutHeightRef = useRef(0)
  const contentHeightRef = useRef(0)
  const scrollOffsetRef = useRef(0)
  const nearBottomRef = useRef(true)
  const positionedScopeRef = useRef<string | null>(null)
  const lastHeadIdRef = useRef<string | null>(null)
  const lastTailIdRef = useRef<string | null>(null)
  const lastPendingRef = useRef<string | null>(null)
  const prependAnchorRef = useRef<{
    contentHeight: number
    offsetY: number
    prevHeadId: string | null
  } | null>(null)
  const sendInFlightRef = useRef(false)
  const [isNearBottom, setIsNearBottom] = useState(true)
  const [hasUnreadBelow, setHasUnreadBelow] = useState(false)

  const scopeKey = botId ? `${state.networkId ?? 'offline'}:${botId}` : null

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  useEffect(() => {
    setEditing(false)
    setComposerFocused(false)
    positionedScopeRef.current = null
    prependAnchorRef.current = null
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [scopeKey])

  useEffect(() => {
    if (botId) {
      void store.selectBot(botId)
    }
  }, [botId, store])

  // Refresh when returning from ticket details so linked ticket completions appear immediately.
  useFocusEffect(
    useCallback(() => {
      if (botId && state.connected) {
        void store.refreshThread(botId, { background: Boolean(store.getState().threads[botId]?.thread) })
        void store.refreshNodes()
      }
    }, [botId, state.connected, store]),
  )

  const threadState = botId ? (state.threads[botId] ?? emptyThreadState()) : emptyThreadState()
  const thread =
    threadState.thread && botId && threadState.thread.bot.bot_id === botId ? threadState.thread : null
  const activeBot = thread?.bot ?? state.bots.find((b) => b.bot_id === botId) ?? null
  const composer = botId ? (state.composers[botId] ?? emptyComposerState()) : emptyComposerState()
  const updateState = botId ? state.updateStateByBot[botId] : undefined

  const messages = thread?.messages ?? []
  const firstMsgId = messages[0]?.message_id ?? null
  const lastMsgId = messages.length > 0 ? messages[messages.length - 1].message_id : null

  const scrollToLatest = useCallback((animated = true) => {
    scrollRef.current?.scrollToEnd({ animated })
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [])

  const handleLayout = useCallback((event: LayoutChangeEvent) => {
    layoutHeightRef.current = event.nativeEvent.layout.height
  }, [])

  const handleScroll = useCallback((event: NativeSyntheticEvent<NativeScrollEvent>) => {
    const { contentOffset, contentSize, layoutMeasurement } = event.nativeEvent
    scrollOffsetRef.current = contentOffset.y
    contentHeightRef.current = contentSize.height
    layoutHeightRef.current = layoutMeasurement.height
    const distance = contentSize.height - contentOffset.y - layoutMeasurement.height
    const near = distance <= NEAR_BOTTOM_THRESHOLD_PX
    nearBottomRef.current = near
    setIsNearBottom(near)
    if (near) setHasUnreadBelow(false)
  }, [])

  const handleContentSizeChange = useCallback(
    (_width: number, nextHeight: number) => {
      contentHeightRef.current = nextHeight
      if (!scopeKey || !thread) return

      // Initial open: position on latest message immediately.
      if (positionedScopeRef.current !== scopeKey) {
        positionedScopeRef.current = scopeKey
        lastHeadIdRef.current = firstMsgId
        lastTailIdRef.current = lastMsgId
        lastPendingRef.current = thread.pending ?? null
        prependAnchorRef.current = null
        scrollRef.current?.scrollToEnd({ animated: false })
        nearBottomRef.current = true
        setIsNearBottom(true)
        setHasUnreadBelow(false)
        return
      }

      // Preserve viewport position when older messages are prepended.
      if (prependAnchorRef.current && firstMsgId !== prependAnchorRef.current.prevHeadId) {
        const anchor = prependAnchorRef.current
        const delta = Math.max(0, nextHeight - anchor.contentHeight)
        const targetY = Math.max(0, anchor.offsetY + delta)
        scrollRef.current?.scrollTo({ y: targetY, animated: false })
        scrollOffsetRef.current = targetY
        const distance = nextHeight - targetY - layoutHeightRef.current
        const near = distance <= NEAR_BOTTOM_THRESHOLD_PX
        nearBottomRef.current = near
        setIsNearBottom(near)
        prependAnchorRef.current = null
        lastHeadIdRef.current = firstMsgId
      }
    },
    [scopeKey, thread, firstMsgId, lastMsgId],
  )

  // Follow new messages / pending only when already near bottom; otherwise surface unread jump button.
  useEffect(() => {
    if (!scopeKey || !thread || positionedScopeRef.current !== scopeKey) return
    const tailAdvanced =
      lastMsgId !== lastTailIdRef.current ||
      Boolean(thread.pending && thread.pending !== lastPendingRef.current)
    if (tailAdvanced) {
      if (nearBottomRef.current) {
        scrollRef.current?.scrollToEnd({ animated: true })
        setHasUnreadBelow(false)
      } else {
        setHasUnreadBelow(true)
      }
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = thread.pending ?? null
    }
  }, [scopeKey, thread, lastMsgId, thread?.pending])

  async function handleLoadOlder() {
    if (!botId || threadState.loadingOlder) return
    prependAnchorRef.current = {
      contentHeight: contentHeightRef.current,
      offsetY: scrollOffsetRef.current,
      prevHeadId: firstMsgId,
    }
    await store.loadOlderMessages(botId)
  }

  async function handleUpdate(values: MobileBotFormValues, revision?: string) {
    if (!activeBot) return
    const updated = await store.updateBot({
      bot_id: activeBot.bot_id,
      // Strictly forward the form's original base revision — never substitute latest remote revision.
      revision: revision ?? activeBot.revision,
      name: values.name,
      instructions: values.instructions,
      memory: values.memory,
      project: values.project,
      agent: values.agent,
      model: values.model || null,
      target_node: values.target_node,
      cwd: values.cwd,
    })
    if (updated) setEditing(false)
  }

  async function handleSend() {
    if (!botId || sendInFlightRef.current || composer.sending || composer.reconciling) return
    if (composer.uncertain && !composer.reconciled) return
    if (!composer.uncertain && !composer.text.trim()) return
    sendInFlightRef.current = true
    try {
      const sent = await store.sendMessage(botId)
      if (sent) {
        scrollToLatest(true)
      }
    } finally {
      sendInFlightRef.current = false
    }
  }

  function handleQuickPrompt(prompt: string) {
    if (!botId || composerLocked) return
    if (composer.intent !== 'chat' || composer.text.trim().length > 0) return
    store.setDraftText(botId, prompt)
  }

  const now = Date.now()
  const composerLocked = composer.sending || composer.uncertain || composer.reconciling
  const canSendNow =
    state.connected &&
    !composer.sending &&
    !composer.reconciling &&
    (composer.uncertain ? composer.reconciled : Boolean(composer.text.trim()))

  const hasPendingProposal = messages.some((message) =>
    message.proposals.some((proposal) => proposal.state === 'pending'),
  )
  const mood: Mood = !state.connected
    ? 'asleep'
    : moodOf({
        busy: thread?.pending || composer.sending ? 'thinking' : null,
        waiting: hasPendingProposal,
        offline: false,
      })

  const showEmpty = !threadState.loading && !(threadState.error && !thread) && (!thread || messages.length === 0)
  const quickPrompts = activeBot?.project ? QUICK_PROMPTS.project : QUICK_PROMPTS.general
  const showQuickPrompts = Boolean(botId) && !composerLocked && composer.intent === 'chat' && !composer.text.trim()

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <Stack.Screen
        options={{
          title: activeBot?.name ?? 'Bot 对话',
          headerTransparent: false,
          headerTitle: activeBot
            ? () => (
                <ScreenFaces>
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel={`${activeBot.name}，${editing ? '返回对话' : '打开 Bot 设置'}`}
                    onPress={() => {
                      store.resetUpdateError(activeBot.bot_id)
                      setEditing((v) => !v)
                    }}
                    className={
                      ios
                        ? 'min-h-11 shrink flex-row items-center gap-2 rounded-pill px-2 active:bg-surface-muted/50'
                        : '-mx-2 min-h-12 shrink flex-row items-center gap-2 self-start rounded-control px-2 active:bg-surface-muted'
                    }
                    style={titleWidth ? { maxWidth: titleWidth } : undefined}
                  >
                    <BotFace
                      bot={{ bot_id: activeBot.bot_id, avatar: null }}
                      mood={mood}
                      size={ios ? 24 : 28}
                    />
                    <Text numberOfLines={1} className="shrink font-medium">
                      {activeBot.name}
                    </Text>
                  </Pressable>
                </ScreenFaces>
              )
            : undefined,
          headerRight: () => (
            <View className="flex-row items-center">
              <Button
                variant="ghost"
                iconOnly
                accessibilityLabel="工单"
                onPress={() => router.push('/tickets')}
              >
                <Icon as={ListChecks} className="size-5" />
              </Button>
              {activeBot ? (
                editing ? (
                  <Button
                    variant="ghost"
                    size="sm"
                    accessibilityLabel="完成 Bot 设置"
                    onPress={() => {
                      store.resetUpdateError(activeBot.bot_id)
                      setEditing(false)
                    }}
                  >
                    <Text>完成</Text>
                  </Button>
                ) : (
                  <Button
                    variant="ghost"
                    iconOnly
                    accessibilityLabel={`${activeBot.name} 设置`}
                    onPress={() => {
                      store.resetUpdateError(activeBot.bot_id)
                      setEditing(true)
                    }}
                  >
                    <Icon as={Settings} className="size-5" />
                  </Button>
                )
              ) : null}
            </View>
          ),
        }}
      />

      <KeyboardAvoidingView
        className="flex-1"
        behavior={ios ? 'padding' : undefined}
        keyboardVerticalOffset={ios ? 88 : 0}
      >
        {editing && activeBot ? (
          <ScrollView
            className="flex-1"
            contentContainerClassName="w-full max-w-3xl self-center gap-4 px-4 pb-8 pt-3"
            keyboardShouldPersistTaps="handled"
          >
            <MobileBotForm
              key={`${state.networkId ?? 'offline'}:${activeBot.bot_id}`}
              mode="edit"
              bot={activeBot}
              nodes={state.nodes}
              nodesLoading={state.nodesLoading}
              nodesError={state.nodesError}
              pendingRequest={updateState?.pendingRequest}
              busy={Boolean(updateState?.busy)}
              error={updateState?.error ?? null}
              uncertain={Boolean(updateState?.uncertain)}
              reconciled={Boolean(updateState?.reconciled)}
              reconciling={Boolean(updateState?.reconciling)}
              onSubmit={handleUpdate}
              onCancel={() => setEditing(false)}
              onRefresh={() => void store.reconcileUpdate(activeBot.bot_id)}
              onRefreshNodes={() => void store.refreshNodes()}
            />
          </ScrollView>
        ) : (
          <ScreenFaces>
            <View className="relative flex-1">
              <ScrollView
                ref={scrollRef}
                className="flex-1"
                contentContainerClassName={cn(
                  'w-full max-w-3xl self-center gap-5 px-4 pb-6 pt-3',
                  showEmpty && 'grow justify-center',
                )}
                keyboardDismissMode="interactive"
                keyboardShouldPersistTaps="handled"
                refreshControl={
                  botId && state.connected ? (
                    <RefreshControl
                      refreshing={threadState.refreshing}
                      onRefresh={() => {
                        void store.refreshThread(botId)
                        void store.refreshNodes()
                      }}
                    />
                  ) : undefined
                }
                onLayout={handleLayout}
                onScroll={handleScroll}
                scrollEventThrottle={16}
                onContentSizeChange={handleContentSizeChange}
              >
                {threadState.replicaLagging ? (
                  <AlertPanel>
                    <Text className="text-xs text-warning">最新改动正在同步到当前节点，已保留最新结果。</Text>
                  </AlertPanel>
                ) : null}

                {threadState.error && thread && botId ? (
                  <AlertPanel>
                    <Text className="text-xs text-danger">刷新失败：{threadState.error}</Text>
                    <Button variant="secondary" size="sm" onPress={() => void store.refreshThread(botId)}>
                      <Text>重试刷新</Text>
                    </Button>
                  </AlertPanel>
                ) : null}

                {thread?.next_before && botId ? (
                  <View className="items-center gap-2">
                    <Button
                      variant="secondary"
                      size="sm"
                      onPress={() => void handleLoadOlder()}
                      disabled={threadState.loadingOlder}
                    >
                      <Text>{threadState.loadingOlder ? '加载更早消息中…' : '加载更早消息'}</Text>
                    </Button>
                    {threadState.olderError ? (
                      <Text className="text-xs text-danger">{threadState.olderError}</Text>
                    ) : null}
                  </View>
                ) : null}

                {threadState.loading && !thread ? (
                  <View accessibilityLabel="正在读取对话" className="gap-4 py-4">
                    <Skeleton className="h-12 w-3/5 self-end rounded-[20px]" />
                    <Skeleton className="h-20 w-4/5 rounded-[20px]" />
                  </View>
                ) : threadState.error && !thread ? (
                  <AlertPanel>
                    <Text className="text-sm text-danger">{threadState.error}</Text>
                    {botId ? (
                      <Button variant="secondary" size="sm" onPress={() => void store.refreshThread(botId)}>
                        <Text>重试</Text>
                      </Button>
                    ) : null}
                  </AlertPanel>
                ) : showEmpty ? (
                  <View className="items-center gap-4 px-2 py-6">
                    <BotFace
                      bot={{ bot_id: activeBot?.bot_id ?? botId ?? 'welcome', avatar: null }}
                      mood={mood}
                      size={88}
                    />
                    <View className="items-center gap-1">
                      <Text role="heading" className="text-center text-lg font-medium">
                        {activeBot?.name ?? 'Bot 对话'}
                      </Text>
                      <Text className="text-center text-sm text-secondary">
                        {state.connected
                          ? showQuickPrompts ? '可以从下面的话题开始。' : '发一条消息开始对话。'
                          : '当前离线，连上设备后即可继续对话。'}
                      </Text>
                    </View>
                    {showQuickPrompts ? (
                      <View className="w-full flex-row flex-wrap justify-center gap-2 pt-1">
                        {quickPrompts.map((prompt) => (
                          <Button
                            key={prompt}
                            variant="secondary"
                            className="max-w-full rounded-pill px-4 py-2"
                            onPress={() => handleQuickPrompt(prompt)}
                          >
                            <Text className="shrink text-center text-sm text-secondary">{prompt}</Text>
                          </Button>
                        ))}
                      </View>
                    ) : null}
                  </View>
                ) : (
                  messages.map((message) => {
                    const isUser = message.role === 'user'
                    const isError = message.role === 'error'
                    const timeLabel = listTime(message.created_at_ms, now)

                    return (
                      <View key={message.message_id} className="gap-3">
                        {isUser ? (
                          <View className="max-w-[85%] items-end gap-1 self-end">
                            <View className="rounded-[20px] bg-surface-muted px-4 py-3">
                              <Text selectable className="text-base leading-6 text-foreground">
                                {message.content}
                              </Text>
                            </View>
                            <Text
                              className="px-1 text-xs text-muted"
                              style={{ fontVariant: ['tabular-nums'] }}
                            >
                              {timeLabel}
                            </Text>
                          </View>
                        ) : isError ? (
                          <View className="max-w-[92%] items-start gap-1">
                            <View className="gap-1.5 rounded-[20px] border border-danger-border bg-danger-subtle px-4 py-3">
                              <View className="flex-row items-center gap-1.5">
                                <Icon as={CircleX} className="size-4 text-danger" />
                                <Text className="text-xs font-medium text-danger">回复异常</Text>
                              </View>
                              <Text selectable className="text-sm leading-5 text-danger">
                                {message.content}
                              </Text>
                            </View>
                            <Text
                              className="px-1 text-xs text-muted"
                              style={{ fontVariant: ['tabular-nums'] }}
                            >
                              {timeLabel}
                            </Text>
                          </View>
                        ) : (
                          <View className="w-full items-start gap-1">
                            <Text selectable className="text-base leading-6 text-foreground">
                              {message.content}
                            </Text>
                            <Text
                              className="text-xs text-muted"
                              style={{ fontVariant: ['tabular-nums'] }}
                            >
                              {timeLabel}
                            </Text>
                          </View>
                        )}

                        {message.proposals.map((proposal) => {
                          const key = `${botId}:${proposal.proposal_id}`
                          const decisionState =
                            state.proposalDecisions[key] ?? emptyProposalDecisionState()
                          return (
                            <MobileProposalCard
                              key={`${state.networkId ?? 'offline'}:${botId}:${proposal.proposal_id}`}
                              proposal={proposal}
                              botDefaultNode={activeBot?.target_node}
                              nodes={state.nodes}
                              nodesLoading={state.nodesLoading}
                              nodesError={state.nodesError}
                              decisionState={decisionState}
                              rpc={ready ? rpc : null}
                              onDispatch={async (draft: TicketDraft) => {
                                if (!botId) return
                                await store.decideProposal(botId, proposal.proposal_id, 'dispatch', draft)
                              }}
                              onDismiss={async () => {
                                if (!botId) return
                                await store.decideProposal(botId, proposal.proposal_id, 'dismiss')
                              }}
                              onRefresh={() => botId && void store.refreshThread(botId)}
                              onReconcile={() =>
                                botId && void store.reconcileProposal(botId, proposal.proposal_id)
                              }
                              onRefreshNodes={() => void store.refreshNodes()}
                            />
                          )
                        })}
                      </View>
                    )
                  })
                )}

                {thread?.pending && botId ? (
                  <View
                    role="status"
                    accessibilityLiveRegion="polite"
                    className="flex-row items-center justify-between gap-2 pt-1"
                  >
                    <View className="flex-row items-center gap-2">
                      <BotFace
                        bot={{ bot_id: activeBot?.bot_id ?? botId, avatar: null }}
                        mood={state.connected ? 'thinking' : 'asleep'}
                        size={24}
                      />
                      <Text className="text-sm text-secondary">
                        {state.connected ? '正在思考…' : '等待重新连接…'}
                      </Text>
                    </View>
                    <Button
                      variant="ghost"
                      size="sm"
                      disabled={threadState.refreshing}
                      onPress={() => void store.refreshThread(botId)}
                    >
                      <Text>{threadState.refreshing ? '刷新中…' : '刷新'}</Text>
                    </Button>
                  </View>
                ) : null}
              </ScrollView>

              {!isNearBottom && thread && messages.length > 0 ? (
                <View pointerEvents="box-none" className="absolute bottom-3 right-4">
                  <Button
                    variant="secondary"
                    size="sm"
                    iconOnly={!hasUnreadBelow}
                    className="rounded-pill bg-surface"
                    accessibilityLabel={hasUnreadBelow ? '有新消息，跳到最新' : '跳到最新'}
                    onPress={() => scrollToLatest(true)}
                  >
                    <Icon as={ArrowDown} className="size-4" />
                    {hasUnreadBelow ? <Text>新消息</Text> : null}
                  </Button>
                </View>
              ) : null}
            </View>

            {botId ? (
              <View className="gap-2 bg-background px-4 pb-3 pt-2">
                <View className="w-full max-w-3xl gap-2 self-center">
                  {!state.connected ? <OfflineBar chat className="self-center" /> : null}

                  {composer.error || composer.uncertain ? (
                    <AlertPanel>
                      <Text
                        role="alert"
                        className={composer.error ? 'text-xs text-danger' : 'text-xs text-secondary'}
                      >
                        {composer.error ??
                          (composer.reconciled
                            ? '暂时没看到这条消息，可以重试发送。'
                            : '发送结果待确认，内容已保留，请先检查发送状态。')}
                      </Text>
                      {composer.uncertain ? (
                        <View className="flex-row flex-wrap gap-2">
                          <Button
                            variant="secondary"
                            size="sm"
                            onPress={() => void store.reconcileSend(botId)}
                            disabled={composer.reconciling || composer.sending}
                          >
                            <Text>{composer.reconciling ? '正在检查…' : '检查发送状态'}</Text>
                          </Button>
                          <Button size="sm" onPress={() => void handleSend()} disabled={!canSendNow}>
                            <Text>重试</Text>
                          </Button>
                        </View>
                      ) : null}
                    </AlertPanel>
                  ) : null}

                  <View
                    className={cn(
                      'gap-1 rounded-panel border bg-surface p-1.5',
                      composerFocused ? 'border-strong' : 'border-border',
                    )}
                  >
                    {composer.intent === 'ticket' ? (
                      <View className="flex-row items-center justify-between gap-2 px-2.5 pt-0.5">
                        <View className="min-w-0 flex-1 flex-row items-center gap-1.5">
                          <Icon as={ScrollText} className="size-3.5 text-secondary" />
                          <Text numberOfLines={1} className="shrink text-xs font-medium text-secondary">
                            工单草稿 · 确认后才会派发
                          </Text>
                        </View>
                        <Button
                          variant="ghost"
                          size="sm"
                          iconOnly
                          accessibilityLabel="退出工单草稿模式"
                          disabled={composerLocked}
                          onPress={() => store.setDraftIntent(botId, 'chat')}
                        >
                          <Icon as={X} className="size-3.5 text-muted" />
                        </Button>
                      </View>
                    ) : null}

                    <View className="flex-row items-end gap-1">
                      <Button
                        variant={composer.intent === 'ticket' ? 'secondary' : 'ghost'}
                        size="sm"
                        iconOnly
                        className="rounded-pill"
                        accessibilityLabel={
                          composer.intent === 'ticket' ? '切换为普通对话模式' : '切换为工单草稿模式'
                        }
                        accessibilityState={{ selected: composer.intent === 'ticket' }}
                        disabled={composerLocked}
                        onPress={() => {
                          if (!composerLocked) {
                            store.setDraftIntent(botId, composer.intent === 'ticket' ? 'chat' : 'ticket')
                          }
                        }}
                      >
                        <Icon
                          as={ScrollText}
                          className={
                            composer.intent === 'ticket'
                              ? 'size-4 text-foreground'
                              : 'size-4 text-secondary'
                          }
                        />
                      </Button>

                      <Input
                        multiline
                        maxFontSizeMultiplier={2}
                        textAlignVertical="center"
                        accessibilityLabel={composer.intent === 'ticket' ? '工单草稿内容' : '消息内容'}
                        placeholder={
                          !state.connected
                            ? '离线中，连接后可发送…'
                            : composer.intent === 'ticket'
                              ? '描述需要执行的任务，将整理为工单草稿…'
                              : `发给 ${activeBot?.name ?? 'Bot'}…`
                        }
                        value={composer.text}
                        onChangeText={(text) => store.setDraftText(botId, text)}
                        onFocus={() => setComposerFocused(true)}
                        onBlur={() => setComposerFocused(false)}
                        editable={!composerLocked}
                        className="max-h-36 min-h-11 flex-1 border-0 bg-transparent px-2 py-2.5 text-base leading-6"
                      />

                      <Button
                        iconOnly
                        size="sm"
                        className="rounded-pill"
                        accessibilityLabel={
                          composer.sending
                            ? '发送中'
                            : composer.uncertain
                              ? '重试发送'
                              : composer.intent === 'ticket'
                                ? '生成工单草稿'
                                : '发送'
                        }
                        accessibilityState={{ busy: composer.sending }}
                        disabled={!canSendNow}
                        onPress={() => void handleSend()}
                      >
                        <Icon as={composer.sending ? LoaderCircle : ArrowUp} />
                      </Button>
                    </View>
                  </View>
                </View>
              </View>
            ) : null}
          </ScreenFaces>
        )}
      </KeyboardAvoidingView>
    </SafeAreaView>
  )
}
