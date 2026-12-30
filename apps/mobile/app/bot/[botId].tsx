import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Icon } from '@/components/arc/icon'
import { ChatComposer, ChatLayout, ChatMessageRow, ConversationTitle } from '@/features/chat/conversation'
import { AlertPanel } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { BotFace, ScreenFaces } from '@/components/bot-face'
import { OfflineBar } from '@/components/connection-pill'
import { phoneReplies } from '@/features/bots/phone-history'
import { askPhone, usePhoneBots } from '@/features/bots/phone-context'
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
  Ellipsis,
  ScrollText,
  X,
} from 'lucide-react-native'
import { useCallback, useEffect, useRef, useState, type ComponentRef } from 'react'
import {
  ActionSheetIOS,
  Alert,
  Keyboard,
  Platform,
  type TextInput,
  RefreshControl,
  ScrollView,
  View,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
} from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const NEAR_BOTTOM_THRESHOLD_PX = 96

const QUICK_PROMPTS = {
  project: [
    '帮我检查项目，先别改代码',
    '整理最近的改动',
  ],
  general: [
    '帮我梳理今天的安排',
    '一起想个新点子',
  ],
} as const

export default function BotThreadScreen() {
  const router = useRouter()
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const { ready } = useDevice()
  const { state, store } = useBots()
  const phone = usePhoneBots()
  const [editing, setEditing] = useState(false)
  const input = useRef<ComponentRef<typeof TextInput>>(null)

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
  }, [botId, store, state.networkId])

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
  const local = botId ? phone?.history.view(botId, thread) : undefined
  const activeBot = thread?.bot ?? state.bots.find(b => b.bot_id === botId) ?? phone?.history.bots.find(b => b.bot_id === botId) ?? local?.bot ?? null
  const nodeDraft = state.composers[botId] ?? emptyComposerState()
  const direct = Boolean(phoneReplies(local, state.connected) && nodeDraft.intent === 'chat' && !nodeDraft.uncertain && !nodeDraft.sending && !nodeDraft.reconciling)
  const composer = direct && local
    ? { ...emptyComposerState(), text: local.busy ? '' : local.draft, sending: local.busy, error: local.error ?? null }
    : nodeDraft
  function setText(text: string) {
    if (direct) phone?.history.draft(botId, text)
    else store.setDraftText(botId, text)
  }
  const updateState = botId ? state.updateStateByBot[botId] : undefined

  const messages = local?.messages ?? thread?.messages ?? []
  const firstMsgId = messages[0]?.message_id ?? null
  const lastMsgId = messages.length > 0 ? messages[messages.length - 1].message_id : null

  const scrollToLatest = useCallback((animated = true) => {
    scrollRef.current?.scrollToEnd({ animated })
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [])

  const handleLayout = useCallback((event: LayoutChangeEvent) => {
    const height = event.nativeEvent.layout.height
    if (layoutHeightRef.current && height < layoutHeightRef.current && nearBottomRef.current && input.current?.isFocused()) {
      scrollRef.current?.scrollToEnd({ animated: false })
    }
    layoutHeightRef.current = height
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
      if (!scopeKey || (!thread && !lastMsgId)) return

      // Initial open: position on latest message immediately.
      if (positionedScopeRef.current !== scopeKey) {
        positionedScopeRef.current = scopeKey
        lastHeadIdRef.current = firstMsgId
        lastTailIdRef.current = lastMsgId
        lastPendingRef.current = thread?.pending ?? null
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
    if (!scopeKey || positionedScopeRef.current !== scopeKey) return
    const tailAdvanced =
      lastMsgId !== lastTailIdRef.current ||
      Boolean(thread?.pending && thread.pending !== lastPendingRef.current)
    if (tailAdvanced) {
      if (nearBottomRef.current) {
        scrollRef.current?.scrollToEnd({ animated: true })
        setHasUnreadBelow(false)
      } else {
        setHasUnreadBelow(true)
      }
      lastTailIdRef.current = lastMsgId
      lastPendingRef.current = thread?.pending ?? null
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
    if (local?.unsaved || !botId || sendInFlightRef.current || composer.sending || composer.reconciling) return
    if (composer.uncertain && !composer.reconciled) return
    if (!composer.uncertain && !composer.text.trim()) return
    sendInFlightRef.current = true
    try {
      const sent = direct
        ? activeBot && await phone?.history.send(activeBot, thread, askPhone)
        : !local?.pending && await store.sendMessage(botId)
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
    setText(prompt)
    input.current?.focus()
  }

  function openOptions() {
    Keyboard.dismiss()
    const options = [
      ...(activeBot && state.connected ? [{ text: 'Bot 设置', onPress: () => {
        store.resetUpdateError(activeBot.bot_id)
        setEditing(true)
      } }] : []),
      { text: '查看工单', onPress: () => router.push('/tickets') },
      { text: '取消', style: 'cancel' as const, onPress: () => {} },
    ]
    if (Platform.OS === 'ios') {
      ActionSheetIOS.showActionSheetWithOptions({
        options: options.map(item => item.text), cancelButtonIndex: options.length - 1,
      }, index => options[index]?.onPress())
    } else Alert.alert('对话选项', undefined, options)
  }

  const now = Date.now()
  const composerLocked = Boolean(local?.unsaved) || composer.sending || composer.uncertain || composer.reconciling
  const canSendNow =
    !local?.unsaved &&
    (direct ? Boolean(activeBot) : state.connected && !local?.pending) &&
    !composer.sending &&
    !composer.reconciling &&
    (composer.uncertain ? composer.reconciled : Boolean(composer.text.trim()))

  const hasPendingProposal = messages.some((message) =>
    message.proposals.some((proposal) => proposal.state === 'pending'),
  )
  const mood: Mood = !state.connected && !direct
    ? 'asleep'
    : moodOf({
        busy: thread?.pending || composer.sending ? 'thinking' : null,
        waiting: hasPendingProposal,
        offline: false,
      })

  const showEmpty = !threadState.loading && !(threadState.error && !thread && !direct) && messages.length === 0
  const quickPrompts = activeBot?.project ? QUICK_PROMPTS.project : QUICK_PROMPTS.general
  const showQuickPrompts = Boolean(botId) && !composerLocked && composer.intent === 'chat' && !composer.text.trim()

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <Stack.Screen
        options={{
          title: activeBot?.name ?? 'Bot 对话',
          headerTransparent: false,
          headerTitle: editing ? 'Bot 设置' : () => (
            <ConversationTitle botId={botId} name={activeBot?.name ?? 'Bot 对话'} mood={mood} />
          ),
          headerRight: () => editing ? (
            <Button variant="ghost" accessibilityLabel="完成 Bot 设置" onPress={() => setEditing(false)}>
              <Text>完成</Text>
            </Button>
          ) : (
            <Button variant="ghost" iconOnly accessibilityLabel="对话选项" onPress={openOptions}>
              <Icon as={Ellipsis} className="size-5" />
            </Button>
          ),
        }}
      />

      <ChatLayout>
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
        ) : null}
        {/* Keep proposal edits and scroll position mounted while settings cover the conversation. */}
        <View style={{ flex: 1, display: editing && activeBot ? 'none' : 'flex' }}>
          <ScreenFaces>
            <View className="relative flex-1">
              <ScrollView
                ref={scrollRef}
                className="flex-1"
                contentContainerClassName={cn(
                  'w-full max-w-3xl self-center gap-4 px-4 pb-5 pt-4',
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

                {threadState.loading && !thread && !messages.length ? (
                  <View accessibilityLabel="正在读取对话" className="gap-4 py-4">
                    <Skeleton className="h-12 w-3/5 self-end rounded-[20px]" />
                    <Skeleton className="h-20 w-4/5 rounded-[20px]" />
                  </View>
                ) : threadState.error && !thread && !messages.length && !direct ? (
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
                        {state.connected || direct
                          ? composer.intent === 'ticket' ? '写下想交给设备的任务。' : '今天想聊点什么？'
                          : '点顶部名字，改用手机 API 继续聊。'}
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
                    return (
                      <View key={message.message_id} className="gap-3">
                        <ChatMessageRow role={message.role} content={message.content} time={listTime(message.created_at_ms, now)}
                          avatar={<BotFace bot={{ bot_id: botId, avatar: null }} mood="idle" size={28} still />} />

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

                {local?.busy ? <Text role="status" className="text-sm text-secondary">正在思考…</Text> : null}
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

              {!isNearBottom && messages.length > 0 ? (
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
                  {!state.connected && !direct ? <OfflineBar chat className="self-center" /> : null}
                  {direct && !state.connected && !local?.pending ? (
                    <Text role="status" className="text-xs text-secondary">正在用手机 API 聊天，节点恢复后自动同步。</Text>
                  ) : null}
                  {local?.pending ? (
                    <View className="flex-row items-center gap-2">
                      <Text role="status" className="flex-1 text-xs text-secondary">
                        {local.syncError ?? (local.syncing ? '正在同步…' : '已存本机，连上节点后同步')} · {local.pending} 轮
                      </Text>
                      {local.syncError && phone?.link ? (
                        <Button variant="ghost" size="sm" onPress={() => phone.history.sync(botId, phone.link!)}>
                          <Text>重试同步</Text>
                        </Button>
                      ) : null}
                    </View>
                  ) : null}

                  {local?.unsaved ? (
                    <View className="flex-row items-center gap-2">
                      <Text role="alert" className="flex-1 text-sm text-danger">回复尚未保存，请先释放手机空间。</Text>
                      <Button variant="secondary" size="sm" onPress={() => phone?.history.saveReply(botId)}>
                        <Text>重试保存</Text>
                      </Button>
                    </View>
                  ) : composer.error || composer.uncertain ? (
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

                  <ChatComposer
                    inputRef={input}
                    value={composer.text}
                    onChangeText={setText}
                    locked={composerLocked}
                    sending={composer.sending}
                    canSend={canSendNow}
                    inputLabel={composer.intent === 'ticket' ? '工单草稿内容' : '消息内容'}
                    placeholder={direct ? '发给 ' + activeBot?.name + '…' : !state.connected ? '点顶部名字选择手机 API…' : composer.intent === 'ticket' ? '描述任务…' : `发给 ${activeBot?.name ?? 'Bot'}…`}
                    sendLabel={composer.uncertain ? '重试发送' : composer.intent === 'ticket' ? '生成工单草稿' : '发送'}
                    onSend={() => void handleSend()}
                    banner={composer.intent === 'ticket' ? (
                      <View className="flex-row items-center gap-2 ps-3">
                        <Icon as={ScrollText} className="size-4 text-secondary" />
                        <Text className="flex-1 text-sm text-secondary">工单草稿 · 确认后才会派发</Text>
                        <Button variant="ghost" iconOnly accessibilityLabel="退出工单草稿模式" disabled={composerLocked}
                          onPress={() => store.setDraftIntent(botId, 'chat')}><Icon as={X} /></Button>
                      </View>
                    ) : null}
                    leading={composer.intent === 'chat' ? (
                      <Button variant="ghost" iconOnly accessibilityLabel="切换为工单草稿模式" disabled={composerLocked || !state.connected || Boolean(local?.pending)}
                        onPress={() => { store.setDraftIntent(botId, 'ticket'); input.current?.focus() }}>
                        <Icon as={ScrollText} className="size-5" />
                      </Button>
                    ) : null}
                  />
                </View>
              </View>
            ) : null}
          </ScreenFaces>
        </View>
      </ChatLayout>
    </SafeAreaView>
  )
}
