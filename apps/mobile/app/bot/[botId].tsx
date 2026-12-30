import { Button } from '@/components/arc/button'
import { Skeleton } from '@/components/arc/feedback'
import { Icon } from '@/components/arc/icon'
import { PopoverPanel } from '@/components/arc/popover'
import { ChatComposer, ChatLayout, ChatMessageRow, ConversationTitle, requestPhoneModeConsent } from '@/features/chat/conversation'
import { AlertPanel } from '@/components/arc/surface'
import { Text } from '@/components/arc/text'
import { BotFace, ScreenFaces } from '@/components/bot-face'
import { useWorkspace } from '@/data/context'
import { OfflineBar } from '@/components/connection-pill'
import { botSettingsExitAction, ticketDraftAvailability } from '@/features/bots/bot-settings-state'
import { activeDraftTarget, draftNeedsConfirmation, nodeCanReply, phoneReplies, sameDraftTarget, type DraftTarget } from '@vibeface/client/bot-history.ts'
import { askPhone, usePhoneBots } from '@/features/bots/phone-context'
import { MobileBotForm, type MobileBotFormHandle, type MobileBotFormStatus, type MobileBotFormValues } from '@/features/bots/bot-form'
import { MobileProposalCard } from '@/features/bots/proposal-card'
import { listTime, showMessageTime } from '@/lib/time'
import { cn } from '@/lib/utils'
import type { Mood } from '@vibeface/client/avatar/face.ts'
import { moodOf } from '@vibeface/client/avatar/mood.ts'
import { BOT_AGENT_LABELS, isBotAgent, type TicketDraft } from '@vibeface/client/bots.ts'
import { useBots } from '@vibeface/client/bots-context.tsx'
import {
  emptyComposerState,
  emptyProposalDecisionState,
  emptyThreadState,
} from '@vibeface/client/bots-store.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { Stack, useFocusEffect, useLocalSearchParams, usePreventRemove, useRouter } from 'expo-router'
import {
  ArrowDown,
  ClipboardList,
  Ellipsis,
  Plus,
  ScrollText,
  X,
} from 'lucide-react-native'
import { useCallback, useEffect, useRef, useState, type ComponentRef } from 'react'
import {
  ActionSheetIOS,
  Alert,
  BackHandler,
  Keyboard,
  Modal,
  Platform,
  Pressable,
  type TextInput,
  RefreshControl,
  ScrollView,
  View,
  type LayoutChangeEvent,
  type NativeScrollEvent,
  type NativeSyntheticEvent,
} from 'react-native'
import { useReducedMotion } from 'react-native-reanimated'
import { SafeAreaView, useSafeAreaInsets } from 'react-native-safe-area-context'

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
  const workspace = useWorkspace()
  const insets = useSafeAreaInsets()
  const reduced = useReducedMotion()
  const { botId } = useLocalSearchParams<{ botId: string }>()
  const { ready } = useDevice()
  const { state, store } = useBots()
  const phone = usePhoneBots()
  const [editing, setEditing] = useState(false)
  const [plusOpen, setPlusOpen] = useState(false)
  const [formStatus, setFormStatus] = useState<MobileBotFormStatus>({
    dirty: false,
    busy: false,
    reconciling: false,
    uncertain: false,
    reconciled: false,
    canSubmit: false,
  })
  const formRef = useRef<MobileBotFormHandle | null>(null)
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

  const scopeKey = botId ? JSON.stringify([workspace.networkId, workspace.deviceId, botId]) : null

  const rpc = useCallback(
    (method: string, params: Record<string, unknown>) => ready!.rpc(method, params),
    [ready],
  )

  useEffect(() => {
    setEditing(Boolean(phone?.settings.has(botId)))
    setPlusOpen(false)
    positionedScopeRef.current = null
    prependAnchorRef.current = null
    nearBottomRef.current = true
    setIsNearBottom(true)
    setHasUnreadBelow(false)
  }, [scopeKey, phone?.settings, botId])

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

  const closeSettings = useCallback(() => {
    phone?.settings.delete(botId)
    setEditing(false)
  }, [phone?.settings, botId])

  const requestCloseSettings = useCallback(() => {
    const action = botSettingsExitAction(formStatus)
    if (action === 'blocked') return
    if (action === 'confirm') {
      Alert.alert(
        '放弃未保存的修改？',
        formStatus.uncertain
          ? '上次保存结果待确认，离开前建议先刷新状态。确定要离开吗？'
          : '你对 Bot 设置的修改尚未保存。',
        [
          { text: '继续编辑', style: 'cancel' },
          { text: '放弃修改', style: 'destructive', onPress: closeSettings },
        ],
      )
      return
    }
    closeSettings()
  }, [formStatus, closeSettings])

  useEffect(() => {
    if (!editing) return
    const sub = BackHandler.addEventListener('hardwareBackPress', () => {
      requestCloseSettings()
      return true
    })
    return () => sub.remove()
  }, [editing, requestCloseSettings])

  usePreventRemove(editing, requestCloseSettings)

  const threadState = botId ? (state.threads[botId] ?? emptyThreadState()) : emptyThreadState()
  const thread =
    threadState.thread && botId && threadState.thread.bot.bot_id === botId ? threadState.thread : null
  const local = botId ? phone?.history.view(botId, thread) : undefined
  const activeBot = thread?.bot ?? state.bots.find(b => b.bot_id === botId) ?? phone?.history.bots.find(b => b.bot_id === botId) ?? local?.bot ?? null
  const nodeDraft = state.composers[botId] ?? emptyComposerState()
  const nodeWriteLocked = Boolean(nodeDraft.uncertain || nodeDraft.sending || nodeDraft.reconciling)
  const ticketMode = nodeDraft.intent === 'ticket'
  const nodeAvailable = nodeCanReply(state.connected, state.nodes, activeBot?.agent)
  const direct = Boolean(phoneReplies(local, nodeAvailable) && !ticketMode && !nodeWriteLocked)
  const useDurableChatDraft = Boolean(phone && local && !ticketMode && !nodeWriteLocked)
  const composer = useDurableChatDraft && local
    ? { ...emptyComposerState(), text: local.busy ? '' : local.draft, sending: local.busy, error: local.error ?? nodeDraft.error ?? null }
    : nodeDraft
  function setText(text: string) {
    if (!botId) return
    if (ticketMode || nodeWriteLocked || !phone) {
      if (ticketMode) phone?.history.saveTicketDraft(botId, text)
      store.setDraftText(botId, text)
      return
    }
    if (nodeDraft.error) store.clearSendError(botId)
    phone.history.draft(botId, text, activeDraftTarget(local, nodeAvailable))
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
    if (!activeBot || !state.connected) return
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
    if (updated) closeSettings()
  }

  function targetLabel(target: DraftTarget | undefined) {
    if (target?.kind === 'phone') return `手机 API（${new URL(target.apiBaseUrl).host} · ${target.apiModel}）`
    const agent = activeBot && isBotAgent(activeBot.agent) ? BOT_AGENT_LABELS[activeBot.agent] : activeBot?.agent
    return `节点（${agent ?? '节点服务'}）`
  }

  async function executeSend(confirmedTarget?: DraftTarget) {
    if (local?.unsaved || !botId || sendInFlightRef.current || composer.sending || composer.reconciling) return
    if (composer.uncertain && !composer.reconciled) return
    if (!composer.uncertain && !composer.text.trim()) return
    if (confirmedTarget && phone) {
      const current = store.getState()
      const currentTarget = activeDraftTarget(phone.history.view(botId, current.threads[botId]?.thread),
        nodeCanReply(current.connected, current.nodes, activeBot?.agent))
      if (!sameDraftTarget(confirmedTarget, currentTarget)) return
      if (!phone.history.confirmDraftTarget(botId, confirmedTarget)) return
    }
    sendInFlightRef.current = true
    try {
      if (direct) {
        const sent = activeBot ? await phone?.history.send(activeBot, thread, askPhone) : false
        if (sent) scrollToLatest(true)
        return
      }
      if (local?.pending) return
      if (ticketMode) {
        if (!nodeDraft.uncertain && phone && !phone.history.saveTicketDraft(botId, '')) return
        const sent = await store.sendMessage(botId)
        if (sent) {
          store.setDraftIntent(botId, 'chat')
          scrollToLatest(true)
        } else if (store.getState().composers[botId]?.text === composer.text && !store.getState().composers[botId]?.uncertain) {
          phone?.history.saveTicketDraft(botId, composer.text)
        }
        return
      }
      // Hand off once. Only the Node store owns an in-flight or unconfirmed write.
      if (!nodeDraft.uncertain) {
        if (phone && !phone.history.clearDraft(botId)) return
        store.setDraftText(botId, composer.text)
      }
      const sent = await store.sendMessage(botId)
      const after = store.getState()
      const result = after.composers[botId]
      if (!sent && phone && after.networkId === state.networkId && !result?.uncertain && result?.text === composer.text) {
        phone.history.draft(botId, composer.text, { kind: 'node' })
      }
      if (sent) {
        scrollToLatest(true)
      }
    } finally {
      sendInFlightRef.current = false
    }
  }

  async function handleSend() {
    if (local?.unsaved || !botId || sendInFlightRef.current || composer.sending || composer.reconciling) return
    if (composer.uncertain && !composer.reconciled) return
    if (!composer.uncertain && !composer.text.trim()) return
    if (useDurableChatDraft && draftNeedsConfirmation(local, nodeAvailable)) {
      const nextTarget = activeDraftTarget(local, nodeAvailable)
      Alert.alert(
        nextTarget.kind === 'phone' ? '改用手机 API 发送？' : '改用节点发送？',
        `这条草稿原本准备发给${targetLabel(local?.draftTarget)}，当前回复服务已切换为${targetLabel(nextTarget)}。草稿已保留，确认后再发送。`,
        [
          { text: '取消', style: 'cancel' },
          { text: '继续发送', onPress: () => void executeSend(nextTarget) },
        ],
      )
      return
    }
    await executeSend()
  }

  async function continueOnPhone() {
    if (!phone || !botId || !activeBot) return
    if (local?.unsaved || local?.busy || nodeWriteLocked || ticketMode) return
    await requestPhoneModeConsent({
      botName: activeBot.name,
      mode: 'phone',
      onConfigure: (mode) => router.push({ pathname: '/phone-api', params: { botId, mode } }),
      onConfirm: (model) => {
        if (!phone.history.choose(botId, model, 'phone')) {
          Alert.alert('切换失败', '无法保存回复方式，请检查手机存储。')
        }
      },
    })
  }

  function enterTicketMode() {
    if (!botId || !ticketAction.available) return
    setPlusOpen(false)
    store.setDraftIntent(botId, 'ticket')
    if (local) store.setDraftText(botId, local.ticketDraft)
    input.current?.focus()
  }

  function exitTicketMode() {
    if (!botId || composerLocked) return
    if (phone && !phone.history.saveTicketDraft(botId, nodeDraft.text)) return
    store.setDraftIntent(botId, 'chat')
    if (phone) store.setDraftText(botId, '')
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
  const ticketAction = ticketDraftAvailability({
    connected: state.connected,
    unsaved: Boolean(local?.unsaved),
    busy: Boolean(local?.busy),
    sending: composer.sending,
    reconciling: composer.reconciling,
    uncertain: composer.uncertain,
    pendingPhoneSync: Boolean(local?.pending),
  })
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
          headerBackVisible: !editing,
          gestureEnabled: !editing,
          headerTitle: editing ? 'Bot 设置' : () => (
            <ConversationTitle botId={botId} name={activeBot?.name ?? 'Bot 对话'} mood={mood} />
          ),
          headerLeft: editing ? () => (
            <Button
              variant="ghost"
              accessibilityLabel="取消 Bot 设置"
              disabled={formStatus.busy || formStatus.reconciling}
              onPress={requestCloseSettings}
            >
              <Text>取消</Text>
            </Button>
          ) : undefined,
          headerRight: () => editing ? (
            <Button
              variant="ghost"
              accessibilityLabel={formStatus.busy ? '保存中' : formStatus.uncertain ? '重试保存 Bot 设置' : '保存 Bot 设置'}
              disabled={!state.connected || !formStatus.canSubmit || (!formStatus.dirty && !formStatus.uncertain)}
              onPress={() => formRef.current?.submit()}
            >
              <Text className="font-medium text-foreground">
                {formStatus.busy ? '保存中…' : formStatus.uncertain ? '重试保存' : '保存'}
              </Text>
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
              key={scopeKey}
              mode="edit"
              editDraft={phone?.settings.get(botId)}
              onEditDraft={draft => {
                if (draft) phone?.settings.set(botId, draft)
                else phone?.settings.delete(botId)
              }}
              bot={activeBot}
              nodes={state.nodes}
              nodesLoading={state.nodesLoading}
              nodesError={state.nodesError}
              pendingRequest={updateState?.pendingRequest}
              busy={Boolean(updateState?.busy)}
              error={state.connected ? updateState?.error ?? null : '节点离线，重新连接后可以保存。'}
              uncertain={Boolean(updateState?.uncertain)}
              reconciled={Boolean(updateState?.reconciled)}
              reconciling={Boolean(updateState?.reconciling)}
              hideActions
              formRef={formRef}
              onStatusChange={setFormStatus}
              onSubmit={handleUpdate}
              onCancel={requestCloseSettings}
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
                  messages.map((message, index) => {
                    return (
                      <View key={message.message_id} className="gap-3">
                        <ChatMessageRow role={message.role} content={message.content} time={showMessageTime(messages, index) ? listTime(message.created_at_ms, now) : undefined}
                          avatar={<BotFace bot={{ bot_id: botId, avatar: null }} mood="idle" size={28} still />} />

                        {message.proposals.map((proposal) => {
                          const key = `${botId}:${proposal.proposal_id}`
                          const decisionState =
                            state.proposalDecisions[key] ?? emptyProposalDecisionState()
                          return (
                            <MobileProposalCard
                              key={`${state.networkId ?? 'offline'}:${botId}:${proposal.proposal_id}`}
                              proposal={proposal}
                              edits={phone?.proposals}
                              editKey={key}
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
                  {direct && state.connected && local?.mode === 'auto' && !local.pending && (!nodeAvailable || messages.at(-1)?.role === 'error') ? (
                    <Text role="status" className="text-xs text-secondary">节点暂时无法回复，下一条将使用手机 API。</Text>
                  ) : null}
                  {direct && !state.connected && !local?.pending ? (
                    <Text role="status" className="text-xs text-secondary">正在用手机 API 聊天，节点恢复后自动同步。</Text>
                  ) : null}
                  {local?.pending ? (
                    <View className="flex-row flex-wrap items-center gap-2">
                      <Text role="status" className="min-w-0 flex-1 text-xs text-secondary">
                        {local.syncError ?? (local.syncing ? '正在同步…' : '已存本机，连上节点后同步')} · {local.pending} 轮
                      </Text>
                      {!direct && phone && activeBot ? (
                        <Button variant="secondary" size="sm" disabled={composerLocked || ticketMode} onPress={() => void continueOnPhone()}>
                          <Text>改用手机继续</Text>
                        </Button>
                      ) : null}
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
                          onPress={exitTicketMode}><Icon as={X} /></Button>
                      </View>
                    ) : null}
                    leading={composer.intent === 'chat' ? (
                      <Button variant="ghost" iconOnly accessibilityLabel="更多操作"
                        onPress={() => { Keyboard.dismiss(); setPlusOpen(true) }}>
                        <Icon as={Plus} className="size-5" />
                      </Button>
                    ) : null}
                  />
                  <Modal transparent visible={plusOpen} animationType={reduced ? 'none' : 'fade'} onRequestClose={() => setPlusOpen(false)}>
                    <View className="flex-1 justify-end bg-foreground/20 px-3" style={{ paddingBottom: insets.bottom + 8 }}>
                      <Pressable className="absolute inset-0" accessibilityRole="button" accessibilityLabel="关闭更多操作" onPress={() => setPlusOpen(false)} />
                      <PopoverPanel className="w-full max-w-3xl self-center gap-1">
                        <View className="flex-row items-center justify-between ps-3">
                          <Text role="heading" className="font-medium">更多操作</Text>
                          <Button iconOnly variant="ghost" accessibilityLabel="关闭" onPress={() => setPlusOpen(false)}><Icon as={X} /></Button>
                        </View>
                        <Pressable
                          accessibilityRole="button"
                          accessibilityState={{ disabled: !ticketAction.available }}
                          disabled={!ticketAction.available}
                          onPress={enterTicketMode}
                          className={cn(
                            'min-h-14 flex-row items-center gap-3 rounded-control px-3 py-2.5',
                            ticketAction.available ? 'active:bg-surface-muted' : 'opacity-50',
                          )}
                        >
                          <Icon as={ScrollText} className="size-5 text-foreground" />
                          <View className="min-w-0 flex-1 gap-0.5">
                            <Text className="text-base font-medium text-foreground">生成工单草稿</Text>
                            <Text className="text-xs text-secondary">{ticketAction.reason}</Text>
                          </View>
                        </Pressable>
                        <Pressable
                          accessibilityRole="button"
                          onPress={() => { setPlusOpen(false); router.push('/tickets') }}
                          className="min-h-14 flex-row items-center gap-3 rounded-control px-3 py-2.5 active:bg-surface-muted"
                        >
                          <Icon as={ClipboardList} className="size-5 text-foreground" />
                          <View className="min-w-0 flex-1 gap-0.5">
                            <Text className="text-base font-medium text-foreground">查看工单</Text>
                            <Text className="text-xs text-secondary">查看所有工单状态与结果</Text>
                          </View>
                        </Pressable>
                      </PopoverPanel>
                    </View>
                  </Modal>
                </View>
              </View>
            ) : null}
          </ScreenFaces>
        </View>
      </ChatLayout>
    </SafeAreaView>
  )
}
