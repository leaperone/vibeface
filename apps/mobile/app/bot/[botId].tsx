import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Segmented } from '@/components/arc/segmented'
import { AlertPanel, Card, Empty } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { MobileBotForm, type MobileBotFormValues } from '@/features/bots/bot-form'
import { MobileProposalCard } from '@/features/bots/proposal-card'
import { listTime } from '@/lib/time'
import { resolveTargetNode, type BotSendIntent, type TicketDraft } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import {
  emptyComposerState,
  emptyProposalDecisionState,
  emptyThreadState,
} from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Stack, useFocusEffect, useLocalSearchParams } from 'expo-router'
import { MessageSquare } from 'lucide-react-native'
import { useCallback, useEffect, useRef, useState, type ComponentRef } from 'react'
import {
  KeyboardAvoidingView,
  Platform,
  ScrollView,
  View,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
} from 'react-native'
import { SafeAreaView } from 'react-native-safe-area-context'

const INTENT_OPTIONS = [
  { value: 'chat' as const, label: '对话讨论' },
  { value: 'ticket' as const, label: '生成工单草稿' },
]

const NEAR_BOTTOM_THRESHOLD_PX = 96

export default function BotThreadScreen() {
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const { ready } = useDevice()
  const { state, store } = useBots()
  const [editing, setEditing] = useState(false)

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

  const now = Date.now()
  const defaultNode = activeBot ? resolveTargetNode(activeBot.target_node, state.nodes) : null
  const composerLocked = composer.sending || composer.uncertain || composer.reconciling
  const canSendNow =
    state.connected &&
    !composer.sending &&
    !composer.reconciling &&
    (composer.uncertain ? composer.reconciled : Boolean(composer.text.trim()))

  return (
    <SafeAreaView edges={['left', 'right', 'bottom']} style={{ flex: 1 }}>
      <Stack.Screen
        options={{
          title: activeBot?.name ?? 'Bot 对话',
          headerTransparent: false,
          headerRight: () =>
            activeBot ? (
              <Button
                variant="ghost"
                size="sm"
                onPress={() => {
                  store.resetUpdateError(activeBot.bot_id)
                  setEditing((v) => !v)
                }}
              >
                <Text>{editing ? '完成' : '设置'}</Text>
              </Button>
            ) : null,
        }}
      />

      <KeyboardAvoidingView
        className="flex-1"
        behavior={Platform.OS === 'ios' ? 'padding' : undefined}
        keyboardVerticalOffset={Platform.OS === 'ios' ? 88 : 0}
      >
        {activeBot ? (
          <View className="flex-row flex-wrap items-center justify-between gap-2 border-b border-border px-4 py-2">
            <Text className="min-w-0 flex-1 text-xs text-secondary">
              {[
                activeBot.project ? `项目：${activeBot.project}` : null,
                `代理：${activeBot.agent}${activeBot.model ? ` (${activeBot.model})` : ''}`,
                defaultNode && defaultNode.kind !== 'unset' ? `默认节点：${defaultNode.label}` : null,
                activeBot.cwd ? `目录：${activeBot.cwd}` : null,
              ]
                .filter(Boolean)
                .join(' · ')}
            </Text>
            <Button
              variant="ghost"
              size="sm"
              onPress={() => {
                if (!botId) return
                void store.refreshThread(botId)
                void store.refreshNodes()
              }}
              disabled={threadState.loading || threadState.refreshing}
            >
              <Text>{threadState.refreshing ? '刷新中…' : '刷新'}</Text>
            </Button>
          </View>
        ) : null}

        {editing && activeBot ? (
          <ScrollView
            className="flex-1 px-4"
            contentContainerClassName="gap-4 pb-8 pt-3"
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
          <>
            <View className="relative flex-1">
              <ScrollView
                ref={scrollRef}
                className="flex-1 px-4"
                contentContainerClassName="gap-4 pb-6 pt-3"
                keyboardShouldPersistTaps="handled"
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
                    {threadState.olderError ? <Text className="text-xs text-danger">{threadState.olderError}</Text> : null}
                  </View>
                ) : null}

                {threadState.loading && !thread ? (
                  <View className="gap-3">
                    <Skeleton className="h-24 rounded-panel" />
                    <Skeleton className="h-20 rounded-panel" />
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
                ) : !thread || thread.messages.length === 0 ? (
                  <Empty
                    title={`开始与 ${activeBot?.name ?? 'Bot'} 对话`}
                    glyph={<MessageSquare size={22} />}
                  />
                ) : (
                  thread.messages.map((message) => {
                    const isUser = message.role === 'user'
                    const isError = message.role === 'error'
                    return (
                      <View key={message.message_id} className="gap-2">
                        <Card className={isUser ? 'bg-surface-muted' : undefined}>
                          <View className="flex-row items-center justify-between gap-2">
                            <Text className={`text-xs font-medium ${isError ? 'text-danger' : 'text-secondary'}`}>
                              {isUser ? '你' : isError ? '回复异常' : activeBot?.name ?? 'Bot'}
                            </Text>
                            <Text className="text-xs text-muted">{listTime(message.created_at_ms, now)}</Text>
                          </View>
                          <Text className={`text-sm ${isError ? 'text-danger' : 'text-foreground'}`}>
                            {message.content}
                          </Text>
                        </Card>

                        {message.proposals.map((proposal) => {
                          const key = `${botId}:${proposal.proposal_id}`
                          const decisionState = state.proposalDecisions[key] ?? emptyProposalDecisionState()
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
                              onReconcile={() => botId && void store.reconcileProposal(botId, proposal.proposal_id)}
                              onRefreshNodes={() => void store.refreshNodes()}
                            />
                          )
                        })}
                      </View>
                    )
                  })
                )}

                {thread?.pending && botId ? (
                  <AlertPanel>
                    <View className="flex-row items-center justify-between gap-2">
                      <Text className="text-sm text-secondary">等待 Bot 回复…</Text>
                      <Button variant="ghost" size="sm" onPress={() => void store.refreshThread(botId)}>
                        <Text>刷新</Text>
                      </Button>
                    </View>
                  </AlertPanel>
                ) : null}
              </ScrollView>

              {!isNearBottom && thread && thread.messages.length > 0 ? (
                <View pointerEvents="box-none" className="absolute bottom-3 right-4">
                  <Button variant="secondary" size="sm" onPress={() => scrollToLatest(true)}>
                    <Text>{hasUnreadBelow ? '有新消息 · 跳到最新' : '跳到最新'}</Text>
                  </Button>
                </View>
              ) : null}
            </View>

            {botId ? (
              <View className="gap-2 border-t border-border bg-surface px-4 py-3">
                <Segmented
                  options={INTENT_OPTIONS}
                  value={composer.intent}
                  onChange={(intent: BotSendIntent) => {
                    if (!composerLocked) store.setDraftIntent(botId, intent)
                  }}
                  disabled={composerLocked}
                />
                <Text className="text-xs text-muted">
                  {composer.uncertain
                    ? composer.reconciled
                      ? '暂时没看到这条消息，可以重试发送。'
                      : '内容已保留，请先刷新状态。'
                    : composer.intent === 'ticket'
                      ? '不调用模型，直接整理为待确认工单草稿。'
                      : '发送自然语言消息与 Bot 讨论，或说明需要执行的工作。'}
                </Text>

                {composer.error ? (
                  <AlertPanel>
                    <Text className="text-xs text-danger">{composer.error}</Text>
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

                <Textarea
                  placeholder={
                    composer.intent === 'ticket'
                      ? '输入任务内容，将直接整理为可编辑草稿…'
                      : `发给 ${activeBot?.name ?? 'Bot'}…`
                  }
                  value={composer.text}
                  onChangeText={(text) => store.setDraftText(botId, text)}
                  editable={!composerLocked}
                />

                <Button disabled={!canSendNow} onPress={() => void handleSend()}>
                  <Text>
                    {composer.sending
                      ? '发送中…'
                      : composer.uncertain
                        ? '重试'
                        : composer.intent === 'ticket'
                          ? '生成工单草稿'
                          : '发送'}
                  </Text>
                </Button>
              </View>
            ) : null}
          </>
        )}
      </KeyboardAvoidingView>
    </SafeAreaView>
  )
}
