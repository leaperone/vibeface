import { historySections } from '@vibeface/client/workspace/model.ts'
import { HistoryControls } from '@/features/chat/history-controls'
import { Link, Stack, useFocusEffect, useLocalSearchParams, useRouter } from 'expo-router'
import { useHeaderHeight } from 'expo-router/react-navigation'
import { ArrowDown, Bot, Crown, ListChecks, LoaderCircle, MessageSquareOff, Search, Settings, Star } from 'lucide-react-native'
import { useCallback, useEffect, useMemo, useRef, useState, type ComponentProps } from 'react'
import { FlatList, Platform, ScrollView, Pressable, StyleSheet, View, type NativeScrollEvent } from 'react-native'
import { KeyboardChatScrollView, KeyboardStickyView, useReanimatedKeyboardAnimation } from 'react-native-keyboard-controller'
import Animated, { useAnimatedStyle, useSharedValue } from 'react-native-reanimated'
import { useSafeAreaFrame, useSafeAreaInsets } from 'react-native-safe-area-context'
import { useCSSVariable } from 'uniwind'
import { awaitsDevice, botReach, botCanSend, botReachCopy, composerHint, inputTargetKey, inputIntentLabel, promptIntent, quotePreview, replyUnsettled, starterExamples, reachDevice, type QuotePreview } from '@vibeface/client/chat/protocol.ts'
import { useNotificationRecord } from '@vibeface/client/chat/use-notification-record.ts'
import { useHistoryLocation } from '@vibeface/client/chat/use-history-location.ts'
import { heldMessages, mergedOutcomes, messageTimes, sameReplyText } from '@vibeface/client/chat/timeline.ts'
import { besideStream, emptyHandoffs, presenceOwnRow, replyDuration, type HandoffSummary } from '@vibeface/client/chat/presence.ts'
import { routineState } from '@vibeface/client/chat/companion-recap.ts'
import { cooperationExamples, createdWelcomeLine, firstCooperationCopy, useFirstCooperation } from '@vibeface/client/chat/first-cooperation.ts'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { canRememberMessage } from '@vibeface/client/workspace/memory.ts'
import { setUpOnManager } from '@vibeface/client/identity/copy.ts'
import { messageOf } from '@vibeface/client/lib/node.ts'
import { ErrorText } from '@/components/action'
import { botCopy, routineTargetLabel, scheduleName } from '@vibeface/client/workspace/bot-settings.ts'
import { activityTriggerLabel, conversationCopy, queueMainTextPlaceholder, queueMainTextRefusal } from '@vibeface/client/workspace/labels.ts'
import { unreachable } from '@vibeface/client/workspace/home.ts'
import { botMood, BotFace, ScreenFaces, type FaceBot } from '@/components/bot-face'
import { OfflineBar } from '@/components/connection-pill'
import { EmptyState } from '@/components/kit'
import { privateFiles } from '@/platform/files'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useWorkspace } from '@/data/context'
import { useLive } from '@/data/live'
import type { Attachment, ChatMessage, Conversation, MainSendMode } from '@/data/types'
import { inJobGroup, type InputTarget, type ManagerJob, type Question } from '@vibeface/client/workspace/types.ts'
import type { ReadAttachment } from '@/features/chat/attachments'
import { Composer } from '@/features/chat/composer'
import { Message } from '@/features/chat/message'
import { HandoffStrip } from '@/features/chat/handoff-strip'
import { PresenceRow } from '@/features/chat/presence'
import { QuoteBar } from '@/features/chat/quote'
import { useChatDraftOwner, useDraftView, type ChatDraftOwner } from '@/features/chat/use-chat-draft'
import { chatDrafts } from '@/platform/native-chat-drafts'
import { readingPositions } from '@/platform/reading-position'
import { chatMessageLocation, visibleChatMessageIds, type VisibleChatMessage } from '@/platform/chat-location'
import { IgnoreQuestions, QuestionCard } from '@/features/chat/question-card'
import { questionOpen } from '@vibeface/client/workspace/questions.ts'
import { useChatSummary, type Row } from '@/features/chat/work'
import { RecoveryAlert } from '@/features/recovery/recovery'
import { useWide } from '@/lib/layout'
import { mobilePlatform } from '@/platform'

/** One row of the chat: a message, or a question or status line between them. */
type Entry = { key: string; message: ChatMessage; time?: string; took?: string; grouped: boolean; quote?: QuotePreview } | (Row & { attached?: boolean })

const VIEWABILITY_CONFIG = { viewAreaCoveragePercentThreshold: 20, minimumViewTime: 600 }
const extractRowKey = (row: Entry) => row.key
type QuoteCache = WeakMap<ChatMessage, { target: ChatMessage | undefined; quote: QuotePreview | undefined }>


function awayFromLatest(event: NativeScrollEvent, inset: Pick<NativeScrollEvent['contentInset'], 'top' | 'bottom'>, ios: boolean) {
  const { contentOffset, contentInset, contentSize, layoutMeasurement } = event
  const padding = ios ? contentInset : inset
  const range = Math.max(0, contentSize.height + padding.top + padding.bottom - layoutMeasurement.height)
  const distance = contentOffset.y + (ios ? contentInset.top : 0)
  return contentSize.height > 0 && layoutMeasurement.height > 0 && Math.min(Math.max(0, distance), range) > 64
}

/**
 * Only messages and questions: questions sit right before the first message written after them, 新消息 above what the badge counted and a
 * reply that never came as one line after its message; the newest entry is first for the inverted list. The rest is on the activity page.
 */
function entries(chat: Conversation, failures: ReadonlyMap<string, Row[]>, handoffs: HandoffSummary, bot: FaceBot & { bot_id: string }, offline: boolean, jobs: readonly ManagerJob[], quoteCache: QuoteCache): Entry[] {
  const rows: Entry[] = []
  // As on the web: a message sent while the bot replies waits behind it, or is taken into the running turn; a merged one keeps the outcome.
  const held = heldMessages(jobs), merged = mergedOutcomes(jobs)
  const delivered = (message: ChatMessage): ChatMessage => message.role !== 'user' || message.state ? message
    : held.has(message.message_id) ? { ...message, state: held.get(message.message_id) }
    : merged.has(message.message_id) ? { ...message, state: 'merged', merged: merged.get(message.message_id) } : message
  const question = (item: Question): Entry => ({ key: `q:${item.question_id}`, node: <QuestionCard question={item} answer={chat.answers.get(item.question_id)} /> })
  // The streamed reply and the final one share a row key, so the row updates in place instead of remounting and fading in again.
  const turns = new Set<string>()
  const keyOf = (message: ChatMessage) => {
    if (message.role !== 'assistant' || !message.in_reply_to || turns.has(message.in_reply_to)) return message.message_id
    turns.add(message.in_reply_to)
    return `turn:${message.in_reply_to}`
  }
  // A streamed reply whose final text is already in the history is the same reply: draw it once, whichever side is behind.
  const messages = chat.messages.filter((message) => message.state !== 'streaming' || !message.in_reply_to || !chat.messages.some((other) => other.role === 'assistant'
    && other.state !== 'streaming' && other.in_reply_to === message.in_reply_to && sameReplyText(other.text, message.text)))
  const times = messageTimes(messages.filter((message) => !message.state && !chat.hidden.has(message.message_id)), Date.now())
  // Only the newest reply says how long it took: the trace of the wait that just ended.
  const answered = messages.at(-1)?.role === 'assistant' && !messages.at(-1)?.state ? messages.at(-1) : undefined
  // A quote shows the original while it is drawn here, else the excerpt the Node sent along.
  const drawn = new Map<string, ChatMessage>()
  for (const message of messages) {
    if (!chat.hidden.has(message.message_id) && message.state !== 'streaming' && message.state !== 'interrupted') drawn.set(message.message_id, message)
  }
  const took = answered?.in_reply_to ? replyDuration(drawn.get(answered.in_reply_to)?.created_at_ms ?? messages.find((message) => message.message_id === answered.in_reply_to)?.created_at_ms, answered.created_at_ms) ?? undefined : undefined
  for (const message of messages) {
    rows.push(...(chat.before.get(message.message_id) ?? []).map(question))
    const previous = rows.at(-1)
    const grouped = previous !== undefined && 'message' in previous && !previous.time && previous.message.role === message.role
    if (!chat.hidden.has(message.message_id)) {
      let quote: QuotePreview | undefined
      if (message.quotes) {
        const target = drawn.get(message.quotes)
        const cached = quoteCache.get(message)
        if (cached && cached.target === target) quote = cached.quote
        else {
          quote = quotePreview(message, (id) => drawn.get(id))
          quoteCache.set(message, { target, quote })
        }
      }
      rows.push({ key: keyOf(message), message: delivered(message), time: times.get(message.message_id), took: message === answered ? took : undefined, grouped, quote })
    }
    rows.push(...(failures.get(message.message_id) ?? []).map((row) => ({ ...row, attached: true })))
  }
  rows.push(...chat.rest.map(question))
  // One card is ignored on the card; a pile gets one action for all of it, at the end where the person is.
  const open = [...chat.before.values()].flat().concat(chat.rest).filter((item) => questionOpen(item) && !chat.answers.has(item.question_id))
  if (open.length > 1) rows.push({ key: 'ignore-questions', node: <IgnoreQuestions questions={open} /> })
  const unreadAt = rows.findIndex((row) => ('message' in row ? row.message.message_id : row.key) === chat.unread)
  if (unreadAt >= 0) rows.splice(unreadAt, 0, { key: 'unread', node: <View className="flex-row items-center gap-3"><View className="h-px flex-1 bg-foreground/40" /><Text className="text-sm text-foreground">新消息</Text><View className="h-px flex-1 bg-foreground/40" /></View> })
  // The row under the newest message says what is recorded about it, from the send itself onward. While the last reply
  // still streams, only a new message's own wait gets a row; the rest sits under that reply.
  const streaming = chat.messages.some((message) => message.state === 'streaming')
  const showPresenceRow = Boolean(chat.presence && presenceOwnRow(chat.presence, streaming))
  if (handoffs.items.length) rows.push({
    key: 'handoffs',
    node: <HandoffStrip handoffs={handoffs} botId={bot.bot_id} hideReassurance={Boolean(showPresenceRow && (chat.presence?.hint || chat.presence?.phase === 'offline'))} />,
  })
  if (chat.presence && showPresenceRow) {
    rows.push({ key: 'activity', node: <PresenceRow presence={chat.presence} bot={bot} offline={offline} /> })
  }
  return rows.reverse()
}

/** Inverted, so the leading item is the lower one: a card caused by the message above it stays close to it. */
function Separator({ leadingItem }: { leadingItem: Entry }) {
  return <View className={'grouped' in leadingItem && leadingItem.grouped ? 'h-2' : 'attached' in leadingItem && leadingItem.attached ? 'h-3' : 'h-6'} />
}

/** The composer reads the draft itself, so typing re-renders it and not the chat above it. */
function DraftComposer({ draft, targetBusy, sendMode, targetKind, blocked, placeholder, children, ...props }: { draft: ChatDraftOwner; targetBusy: boolean; sendMode: MainSendMode; targetKind: InputTarget['kind'] } & Omit<ComponentProps<typeof Composer<Attachment>>, 'value' | 'onChange' | 'files' | 'onFiles' | 'onPickFiles' | 'sendLabel' | 'attachDisabled'>) {
  const { text, files, error, snapshot } = useDraftView(draft)
  const intent = promptIntent(text)
  const queueOnly = sendMode.kind === 'queue_main_text'
  const effectiveBlocked = blocked
    ?? (sendMode.kind === 'blocked' ? sendMode.reason
      : queueOnly ? queueMainTextRefusal({ hasFiles: files.length > 0, intent, otherTarget: targetKind !== 'bot_main' })
      : null)
  const queuePlaceholder = queueOnly ? queueMainTextPlaceholder(sendMode.reason) : undefined
  return <Composer {...props} blocked={effectiveBlocked} attachDisabled={queueOnly} placeholder={placeholder ?? queuePlaceholder} sendLabel={inputIntentLabel(intent, targetBusy)} value={text} onChange={draft.changeText} files={files} onFiles={draft.changeFiles} onPickFiles={draft.addFiles}>
    {error || snapshot.missingFiles.length ? <Text accessibilityRole="alert" className="text-sm text-danger">{error || `附件 ${snapshot.missingFiles.join('、')} 已不可用，请重新选择。`}</Text> : null}
    {children}
  </Composer>
}

function Starters({ draft, project, canRun }: { draft: ChatDraftOwner; project: boolean; canRun: boolean }) {
  const { text, files } = useDraftView(draft)
  return text.trim() ? null : <View pointerEvents="box-none" className="flex-row flex-wrap justify-center gap-2">
    {starterExamples({ project, attachments: files.length > 0, canRun }).map((example) => <Button key={example} variant="secondary" className="rounded-pill" onPress={() => draft.changeText(example)}><Text className="text-muted">{example}</Text></Button>)}
  </View>
}

function FirstCooperation({ draft, project, canRun, onSkip }: { draft: ChatDraftOwner; project: boolean; canRun: boolean; onSkip: () => void }) {
  const { text, files } = useDraftView(draft)
  const choose = (example: string) => { if (text.trim() || files.length) return; draft.changeText(example); onSkip() }
  return <View className="w-full gap-3">
    <Text className="text-sm text-muted">{firstCooperationCopy.draftHint}</Text>
    <Text role="heading" className="font-medium">{firstCooperationCopy.firstAsk}</Text>
    <View className="flex-row flex-wrap gap-2">{starterExamples({ project, attachments: files.length > 0, canRun }).map(example => <Button key={example} variant="secondary" disabled={Boolean(text.trim() || files.length)} onPress={() => choose(example)}><Text className="min-w-0 shrink">{example}</Text></Button>)}</View>
    <Text role="heading" className="font-medium">{firstCooperationCopy.agreement} · {firstCooperationCopy.optional}</Text>
    <View className="flex-row flex-wrap gap-2">{cooperationExamples.map(example => <Button key={example.label} variant="secondary" disabled={Boolean(text.trim() || files.length)} onPress={() => choose(botCopy.saveInstructions(example.text))}><Text>{example.label}</Text></Button>)}</View>
    <Button variant="ghost" className="self-start" onPress={onSkip}><Text>{firstCooperationCopy.skip}</Text></Button>
  </View>
}

export default function ChatScreen() {
  const router = useRouter()
  const { botId, routine, message: targetMessage, notification } = useLocalSearchParams<{ botId: string; routine?: string; message?: string; notification?: string }>()
  const workspace = useWorkspace()
  const device = useDevice()
  const insets = useSafeAreaInsets()
  // Only iOS draws the bar over the list; Android's stays opaque above it.
  const ios = Platform.OS === 'ios'
  const barHeight = useHeaderHeight()
  const header = ios ? barHeight : 0
  // iOS sizes a custom title against the whole bar, so a long name or large text ran under the three header buttons; the
  // screen's width less the sidebar, the back button and that button group keeps it truncated before them. Android's
  // title slot already ends where the bar's buttons begin.
  const frame = useSafeAreaFrame().width
  const wide = useWide()
  // Compact iPad windows also need leading room for the system window controls.
  const titleWidth = Platform.OS === 'ios' ? (wide ? frame - 320 : frame) - (Platform.isPad && !wide ? 328 : 248) : undefined
  const background = useCSSVariable('--background')
  const bot = workspace.bots.find((item) => item.bot_id === botId)
  const id = bot?.conversation_id
  const chat = id ? workspace.conversations[id] : undefined
  const live = useLive()
  const liveGeneration = live?.generation
  const latestWorkspace = useRef(workspace)
  latestWorkspace.current = workspace
  const [selectedMainTarget, setSelectedTarget] = useState('main')
  const selectedTarget = routine ? `routine:${routine}` : selectedMainTarget
  const draftScope = { networkId: workspace.networkId ?? '', deviceId: workspace.deviceId ?? '', conversationId: id ?? '', inputTarget: selectedTarget }
  const draftScopeKey = JSON.stringify(draftScope)
  const draft = useChatDraftOwner(draftScope)
  const [sendError, setSendError] = useState('')
  const [sendingScope, setSendingScope] = useState<string | null>(null)
  // The message the next send replies to; it belongs to this chat and clears once a send carrying it is saved.
  const [quoting, setQuoting] = useState<ChatMessage | null>(null)
  const savingDrafts = useRef(new Set<string>())
  const currentScope = useRef(draftScopeKey)
  currentScope.current = draftScopeKey
  useEffect(() => { setSelectedTarget('main'); setQuoting(null) }, [id])
  useEffect(() => { if (routine) setSelectedTarget('main') }, [routine])
  const [routeFocused, setRouteFocused] = useState(false)
  const routeActive = useRef(false)
  useFocusEffect(useCallback(() => { routeActive.current = true; setRouteFocused(true); const close = id ? latestWorkspace.current.actions.open(id) : undefined; return () => { routeActive.current = false; setRouteFocused(false); close?.() } }, [id, live?.generation]))
  const extras = useChatSummary(id ?? '')
  // As on the web: until a device can reply, the empty chat says so and points a manager at the AI settings instead of offering starters.
  const reach = live ? botReach(live.nodes) : 'ready'
  const canSetUp = device.ready?.principal.can_manage === true
  // As on the web: the device to set up, or the one that is away; this phone sets up only the computer it connects through, any other opens its page.
  const target = live ? reachDevice(live.nodes, reach) : undefined
  const entry = device.ready?.entry.device_id
  const setupHref = reach === 'offline' ? (target ? `/device/${target}` as const : '/settings') : target && target !== entry ? `/device/${target}` as const : '/ai'
  // Nothing pushes a device's bot readiness, so while a device that could reply is not ready and this chat is on screen, read it again every 10s, or every 2s while it starts.
  const latestLive = useRef(live)
  latestLive.current = live
  useFocusEffect(useCallback(() => () => { for (const section of historySections) latestLive.current?.cancelHistory(section) }, [id, live?.generation]))
  const awaiting = live ? awaitsDevice(reach) : false, starting = reach === 'starting'
  useFocusEffect(useCallback(() => {
    if (!awaiting) return
    const read = () => { if (latestLive.current && !latestLive.current.refreshing) void latestLive.current.refresh().catch(() => {}) }
    read()
    const timer = setInterval(read, starting ? 2000 : 10000)
    return () => clearInterval(timer)
  }, [awaiting, starting]))
  const keyboard = useReanimatedKeyboardAnimation()
  const dockHeight = useSharedValue(0)
  const list = useRef<FlatList<ReturnType<typeof entries>[number]>>(null)
  const scrollInset = useRef({ id, top: 0, bottom: 0 })
  if (scrollInset.current.id !== id) scrollInset.current = { id, top: 0, bottom: 0 }
  const [scrollButton, setScrollButton] = useState({ id, visible: false })
  const away = useRef(false)
  const positions = useMemo(() => readingPositions(mobilePlatform.storage, { networkId: workspace.networkId ?? '', deviceId: workspace.deviceId ?? '' }), [workspace.networkId, workspace.deviceId])
  const positionKey = JSON.stringify([workspace.networkId, workspace.deviceId, id, targetMessage])
  const restoration = useRef<{ key: string; messageId: string | null; done: boolean }>({ key: '', messageId: null, done: false })
  if (restoration.current.key !== positionKey) {
    const saved = id ? positions.get(id) : null
    restoration.current = { key: positionKey, messageId: targetMessage ?? (saved?.kind === 'message' ? saved.messageId : null), done: false }
  }
  const offline = unreachable(device.link)
  // Times say the date once it is no longer today, so a new day builds the rows again too.
  const day = new Date().toDateString()
  const jobs = live && live.conversationId === id ? live.data?.scheduler?.jobs : undefined
  const handoffs = extras.handoffs ?? emptyHandoffs
  const quoteCache = useRef<QuoteCache>(new WeakMap()).current
  const listed = useMemo(() => chat && bot ? entries(chat, extras.failures, handoffs, bot, offline, jobs ?? [], quoteCache) : [], [chat, extras.failures, handoffs, bot, offline, day, jobs, quoteCache])
  const history = live && live.conversationId === id ? live.data?.history : undefined
  const rows = useMemo<Entry[]>(() => history && live && (!history.messages.complete || !history.questions.complete) ? [...listed, { key: 'history-controls', node: <HistoryControls key={`${live.generation}:${id}`} workspace={live} sections={['messages', 'questions']} /> }] : listed, [listed, history, live, id])
  const latestRows = useRef<Entry[]>(rows)
  latestRows.current = rows
  const [visible, setVisible] = useState<{ id: string; messages: VisibleChatMessage[] }>({ id: '', messages: [] })
  const knownMessages = useMemo(() => new Map(chat?.messages.map((message) => [message.message_id, message.event_hash]) ?? []), [chat?.messages])
  const reading = useRef({ id, positions, live, knownMessages })
  reading.current = { id, positions, live, knownMessages }
  const viewability = useRef((event: Parameters<NonNullable<ComponentProps<typeof FlatList<Entry>>['onViewableItemsChanged']>>[0]) => {
    const current = reading.current
    if (!current.id || !routeActive.current) return
    const messages = event.viewableItems.filter((token) => token.isViewable && 'message' in token.item).map((token) => token.item).filter((item): item is Extract<Entry, { message: ChatMessage }> => 'message' in item && current.knownMessages.get(item.message.message_id) === item.message.event_hash)
    // Delivery marks are drawn onto held messages, which still count as seen; only unsent, streaming or interrupted ones do not.
    const observed = messages.filter((item) => !item.message.state || ['queued', 'merging', 'merged'].includes(item.message.state)).map((item) => ({ message_id: item.message.message_id, event_hash: item.message.event_hash }))
    setVisible((previous) => previous.id === current.id && JSON.stringify(previous.messages) === JSON.stringify(observed) ? previous : { id: current.id ?? '', messages: observed })
    if (!restoration.current.done) return
    const anchor = messages.at(-1)?.message.message_id
    current.positions.save(current.id, away.current && anchor ? { kind: 'message', messageId: anchor } : { kind: 'latest' })
  })
  useEffect(() => {
    if (routeActive.current && visible.id === id && live?.view === 'chat' && live.conversationId === id && live.dataOrigin === 'network') void live.markMessagesRead(visibleChatMessageIds(visible.messages, live.data?.messages ?? [])).catch((cause) => { if (routeActive.current && reading.current.id === id) setSendError(messageOf(cause)) })
  }, [id, visible, live?.view, live?.conversationId, live?.data, live?.notifications, live?.generation])
  const loadOlder = useCallback(() => {
    const current = reading.current
    if (!routeActive.current || !current.id || current.live?.conversationId !== current.id || current.live.dataOrigin !== 'network' || !current.live.connectionOnline || current.live.historyLoading.has('messages') || current.live.data?.history.messages.complete) return
    void current.live.loadHistory('messages').catch((cause) => { if (reading.current.id === current.id) setSendError(messageOf(cause)) })
  }, [])
  const focused = restoration.current.messageId
  const questionIds = [...chat?.before.values() ?? [], chat?.rest ?? []].flat().map((question) => question.question_id)
  const recordLocation = focused ? chatMessageLocation({ messageId: focused, messages: chat?.messages ?? [], questionIds }) : null
  const locatedIndex = rows.findIndex((row) => recordLocation?.kind === 'question' ? row.key === `q:${recordLocation.questionId}` : recordLocation?.kind === 'message' && 'message' in row && row.message.message_id === recordLocation.messageId)
  const location = useHistoryLocation({ workspace: live, active: Boolean(routeFocused && id && !routine && focused), focus: recordLocation?.kind === 'question' ? `question:${recordLocation.questionId}` : focused, found: locatedIndex >= 0 })
  useEffect(() => {
    if (!id || restoration.current.done) return
    if (!focused) restoration.current.done = true
    else if (locatedIndex >= 0) {
      restoration.current.done = true
      away.current = locatedIndex > 1
      requestAnimationFrame(() => list.current?.scrollToIndex({ index: locatedIndex, viewPosition: 1, animated: false }))
    }
  }, [positionKey, focused, locatedIndex])
  const toLatest = () => {
    if (scrollInset.current.id !== id) return
    restoration.current.done = true
    away.current = false
    if (id) positions.save(id, { kind: 'latest' })
    setScrollButton({ id, visible: false })
    list.current?.scrollToOffset({ offset: ios ? -scrollInset.current.top : 0, animated: true })
  }
  // Opening a chat with 新消息 brings it to the top of the screen, the unread under it.
  const unreadIndex = useRef(-1)
  const toUnread = (index: number) => { if (scrollInset.current.id === id) list.current?.scrollToIndex({ index, viewPosition: 1, animated: false }) }
  useEffect(() => {
    const index = unreadIndex.current
    if (index >= 0 && !restoration.current.messageId) requestAnimationFrame(() => toUnread(index))
  }, [id, Boolean(chat?.unread)])
  // The empty state stays centred in the space above the composer instead of riding up with the list.
  const above = useAnimatedStyle(() => ({ paddingBottom: ios
    ? dockHeight.value + Math.max(0, Math.abs(keyboard.height.value) - insets.bottom * keyboard.progress.value)
    : Math.max(0, Math.abs(keyboard.height.value) - insets.bottom) }))
  // Rows get callbacks that keep their identity and read the newest draft and workspace, so history rows skip re-rendering.
  const latestDraft = useRef(draft)
  latestDraft.current = draft
  const quote = useCallback((message: ChatMessage) => setQuoting(message), [])
  // A tap on a quote brings its original to the middle of the screen while it is loaded.
  const jump = useCallback((messageId: string) => {
    const index = latestRows.current.findIndex((row) => 'message' in row && row.message.message_id === messageId)
    if (index < 0) return
    restoration.current.done = true
    list.current?.scrollToIndex({ index, viewPosition: 0.5, animated: true })
  }, [])
  const readAttachment = useCallback<ReadAttachment>((attachment, offset) => {
    const current = latestLive.current
    if (!current || !current.isCurrent() || current.generation !== liveGeneration || current.conversationId !== id) return Promise.reject(new Error('对话或连接已切换，请从原记录重新打开附件。'))
    return current.readArtifactBytes(attachment.hash, offset, id)
  }, [id, liveGeneration, workspace.networkId, workspace.deviceId])
  const attachmentScope = useMemo(() => JSON.stringify([workspace.networkId, workspace.deviceId, id]), [workspace.networkId, workspace.deviceId, id])
  const blocked = chat?.blocked ?? null
  // 重试 on the newest reply once it failed or was stopped, as on the web.
  const newest = chat?.messages.at(-1)
  const asked = newest && ['failed', 'stopped'].includes(newest.status ?? '') ? newest.in_reply_to : undefined
  const unknown = live?.data?.scheduler?.jobs.some((job) => job.message_id === asked && replyUnsettled(job))
  const retryAsked = useCallback(() => latestLive.current && asked ? latestLive.current.retryReply(asked) : Promise.resolve(), [asked])
  const retry = asked && live?.canSaveMessages && !unknown ? retryAsked : undefined
  const retryMessageId = retry && newest ? newest.message_id : null
  const read = live ? readAttachment : undefined
  // Under a streaming reply only what its text does not show: a running tool, a stall, a stop. Kept stable so rows do not re-render per delta.
  const busy = chat?.presence && besideStream(chat.presence.phase) ? chat.presence : undefined
  const activity = useMemo(() => busy, [busy?.phase, busy?.label, busy?.hint, busy?.since, busy?.active])
  const renderItem = useCallback(({ item }: { item: Entry }) => !('message' in item) ? <>{item.node}</> : bot
    ? <Message message={item.message} bot={bot} time={item.time} took={item.took} activity={item.message.state === 'streaming' ? activity : undefined} offline={offline} retry={retryMessageId !== null && item.message.message_id === retryMessageId ? retry : undefined} attachmentScope={attachmentScope} readAttachment={read} onQuote={quote} quote={item.quote} onJump={jump} remember={!routine && canRememberMessage(item.message, device.ready?.principal.device_id, bot.bot_id)} conversationId={id} />
    : null, [bot, offline, retryMessageId, retry, attachmentScope, read, quote, jump, routine, id, device.ready?.principal.device_id, activity])
  const onScrollBeginDrag = useCallback(() => { restoration.current.done = true }, [])
  const onScroll = useCallback(({ nativeEvent }: { nativeEvent: NativeScrollEvent }) => {
    if (scrollInset.current.id !== id) return
    const visible = awayFromLatest(nativeEvent, scrollInset.current, ios)
    away.current = visible
    setScrollButton((current) => current.id === id && current.visible === visible ? current : { id, visible })
  }, [id, ios])
  const onScrollToIndexFailed = useCallback(({ index, averageItemLength }: { index: number; averageItemLength: number }) => {
    if (scrollInset.current.id !== id) return
    list.current?.scrollToOffset({ offset: averageItemLength * index, animated: false })
    setTimeout(() => { if (scrollInset.current.id === id) list.current?.scrollToIndex({ index, viewPosition: 1, animated: false }) }, 100)
  }, [id])
  const renderScrollComponent = useCallback((props: ComponentProps<typeof ScrollView>) => <KeyboardChatScrollView {...props} inverted offset={insets.bottom} keyboardLiftBehavior="whenAtEnd"
    extraContentPadding={ios ? dockHeight : undefined}
    onContentInsetChange={(inset) => { if (scrollInset.current.id === id) scrollInset.current = { id, top: inset.top, bottom: inset.bottom } }} />, [insets.bottom, ios, dockHeight, id])
  const listFooter = useMemo(() => <View style={{ height: header }} />, [header])
  const welcome = useFirstCooperation(mobilePlatform.storage, { networkId: workspace.networkId ?? '', deviceId: workspace.deviceId ?? '', botId: bot?.bot_id ?? '' }, Boolean(routeFocused && !routine && chat?.origin.kind === 'network' && live?.data?.history.messages.complete && !rows.length))

  if (!bot || !id) return <EmptyState icon={Bot} title={botCopy.notFound} className="flex-1 justify-center" />
  const routineTrigger = selectedTarget.startsWith('routine:') ? selectedTarget.slice(8) : null
  // Supplementing a work happens on its own page; this composer sends to the main chat, or to the routine it was opened for.
  const targetOption: { label: string; target: InputTarget } = routineTrigger ? { label: routineTargetLabel(scheduleName(routineTrigger, live?.data?.bot_settings, live?.data?.changes)), target: { kind: 'routine' as const, bot_id: bot.bot_id, trigger: routineTrigger } } : { label: bot.name, target: { kind: 'bot_main' as const, bot_id: bot.bot_id } }
  const inputTarget = targetOption.target
  const targetBusy = inputTarget.kind === 'routine' ? Boolean(live?.data?.scopeJobs.some((job) => job.trigger === inputTarget.trigger && inJobGroup('stoppable', job.state))) : Boolean(chat?.replying)
  const changeTarget = async (inputTarget: string) => {
    const scope = draftScopeKey
    const current = () => routeActive.current && currentScope.current === scope && latestLive.current?.generation === liveGeneration
    if (savingDrafts.current.has(scope)) throw new Error(conversationCopy.draftSavingSwitch)
    const snapshot = await draft.flush()
    if (!current()) return
    if (snapshot.text || snapshot.files.length) {
      const next = { ...draftScope, inputTarget }
      const existing = chatDrafts.read(next)
      if (existing.text || existing.files.length) throw new Error('目标已有草稿，请先处理它，当前草稿已保留。')
      const lease = chatDrafts.lease(snapshot)
      try {
        await privateFiles.run(async (valid) => {
          if (!valid() || !current()) return
          const saved = await chatDrafts.write(next, { text: snapshot.text, files: snapshot.files })
          if (valid() && current() && !await draft.clear(snapshot)) {
            await chatDrafts.clear(next, saved)
            throw new Error('草稿刚有补充，请重新选择目标；新内容已保留。')
          }
        })
      } finally { lease.release() }
    }
    if (current()) {
      setSelectedTarget(inputTarget)
      if (routine && inputTarget !== selectedTarget) router.setParams({ routine: undefined, notification: undefined, message: undefined })
    }
  }
  const send = () => {
    const scope = draftScopeKey
    if (savingDrafts.current.has(scope)) return
    savingDrafts.current.add(scope)
    setSendingScope(scope)
    setSendError('')
    toLatest()
    const quotes = quoting?.message_id
    void (async () => {
      const snapshot = await draft.flush()
      const lease = chatDrafts.lease(snapshot)
      try {
        await workspace.actions.send(id, snapshot.text.trim(), lease.files, { target: targetOption.target, intent: promptIntent(snapshot.text), conversation_id: id, supersede: true, quotes, onSaved: (input) => {
          if (quotes) setQuoting((current) => current?.message_id === quotes ? null : current)
          void draft.clear(snapshot).then((cleared) => {
            if (cleared && routeActive.current && currentScope.current === scope && live?.isCurrent() && latestLive.current?.conversationId === id && (input.target.kind === 'task' || input.target.kind === 'channel_task')) router.push(`/task/${input.target.task_id}`)
          }).catch((cause) => { if (currentScope.current === scope) setSendError(messageOf(cause)) })
        } })
      } finally { lease.release() }
    })().catch((cause) => { if (currentScope.current === scope) setSendError(messageOf(cause)) }).finally(() => {
      savingDrafts.current.delete(scope)
      setSendingScope((current) => current === scope ? null : current)
    })
  }
  // A turn already executing has a device running it, whatever this phone's device list says; a queued one does not.
  const executing = jobs?.some((job) => inJobGroup('executing', job.state))
  const setupHint = !offline && !executing && rows.length && (reach === 'needs_setup' || reach === 'none' || reach === 'offline') ? composerHint({ hasConversation: true, loaded: Boolean(chat), bot: reach }) : ''
  unreadIndex.current = rows.findIndex((row) => row.key === 'unread')
  const mood = offline ? 'asleep' : botMood(bot, workspace, live)
  // The bot's hue carries from its face into the send button and starter chips, so each chat reads as that bot's.
  const title = <Link href={`/b/${bot.bot_id}/about`} asChild>
    <Pressable accessibilityRole="link" accessibilityLabel={[bot.name, workspace.primary === bot.conversation_id ? '主 Bot' : '', 'Bot 信息'].filter(Boolean).join('，')}
      className={ios ? 'min-h-11 shrink flex-row items-center gap-1.5 rounded-pill px-2.5 active:bg-surface-muted/50' : '-mx-2 min-h-12 shrink flex-row items-center gap-2 self-start rounded-control px-2 active:bg-surface-muted'} style={{ maxWidth: titleWidth }}>
      <BotFace bot={bot} mood={mood} size={ios ? 24 : 28} />
      <Text numberOfLines={1} className="shrink font-medium">{bot.name}</Text>
      {workspace.primary === bot.conversation_id ? <Icon as={Star} className="size-3.5 fill-muted text-muted" /> : null}
    </Pressable>
  </Link>
  const runningHandoffs = handoffs.items.filter((item) => item.active).length
  const activityLabel = activityTriggerLabel(extras.attention, runningHandoffs)
  // No background here: the screen paints it, and a painted view would come first natively and hide the list from scrollEdgeEffects.
  return <View className="flex-1">
    <Stack.Screen options={{
      title: bot.name,
      headerRight: () => <View className="flex-row"><Link href={`/b/${bot.bot_id}/activity`} asChild><Button variant="ghost" iconOnly accessibilityLabel={activityLabel}><Icon as={ListChecks} className="size-5" />{extras.attention ? <View pointerEvents="none" className="absolute right-2 top-2 size-2 rounded-pill bg-warning" /> : runningHandoffs ? <View pointerEvents="none" className="absolute right-2 top-2 size-2 rounded-pill bg-info" /> : null}</Button></Link><Link href={{ pathname: '/search', params: { bot: bot.bot_id } }} asChild><Button variant="ghost" iconOnly accessibilityLabel="搜索聊天记录"><Icon as={Search} className="size-5" /></Button></Link><Link href={`/b/${bot.bot_id}/about`} asChild><Button variant="ghost" iconOnly accessibilityLabel={`${bot.name} 设置`}><Icon as={Settings} className="size-5" /></Button></Link></View>,
      // iOS 26 measures the edge blur on the un-inverted list and covers every message once the chat outgrows the screen.
      scrollEdgeEffects: { top: 'hidden', bottom: 'hidden', left: 'hidden', right: 'hidden' },
      headerTransparent: ios,
      ...ios ? {
        headerBlurEffect: 'none',
        headerStyle: { backgroundColor: typeof background === 'string' ? background : undefined },
      } : {},
      headerTitle: () => <ScreenFaces>{title}</ScreenFaces>,
    }} />
    <ScreenFaces><View className="flex-1">
    {/* Always mounted, so the first message sent with the keyboard open lands in the keyboard-aware list. */}
    {routine ? <RoutineRecord workspace={live} botId={bot.bot_id} conversationId={id} trigger={routine} notificationId={notification ?? null} attachmentScope={attachmentScope} readAttachment={read} /> : <FlatList
      key={id}
      ref={list}
      data={rows}
      inverted
      onViewableItemsChanged={viewability.current}
      viewabilityConfig={VIEWABILITY_CONFIG}
      onEndReached={loadOlder}
      onEndReachedThreshold={0.25}
      onScrollBeginDrag={onScrollBeginDrag}
      maintainVisibleContentPosition={scrollButton.id === id && scrollButton.visible ? { minIndexForVisible: 0 } : undefined}
      windowSize={7}
      maxToRenderPerBatch={8}
      updateCellsBatchingPeriod={32}
      keyExtractor={extractRowKey}
      onScrollToIndexFailed={onScrollToIndexFailed}
      onScroll={onScroll}
      scrollEventThrottle={16}
      keyboardDismissMode="interactive"
      keyboardShouldPersistTaps="handled"
      renderScrollComponent={renderScrollComponent}
      contentContainerClassName={ios ? 'w-full max-w-3xl self-center px-4 pt-2 pb-4' : 'w-full max-w-3xl self-center px-4 py-6'}
      // The inverted list's footer is its top: the oldest message starts below the transparent bar.
      ListFooterComponent={listFooter}
      ItemSeparatorComponent={Separator}
      renderItem={renderItem}
    />}
    {routine || rows.length ? null : <Animated.View pointerEvents="box-none" style={[StyleSheet.absoluteFill, { paddingTop: header }, above]}>
      <ScrollView keyboardShouldPersistTaps="handled" contentContainerClassName="grow items-center justify-center gap-4 px-4 py-4">
        <BotFace bot={bot} mood={mood} size={96} />
        <View className="items-center gap-1">
          <Text role="heading" className="text-center text-lg font-medium">{bot.name}</Text>
          {workspace.primary === bot.conversation_id ? <View className="flex-row items-center gap-1">
            <Icon as={Star} className="size-3.5 fill-muted text-muted" /><Text className="text-sm text-muted">主 Bot</Text>
          </View> : null}
        </View>
        {!chat ? <View accessibilityLiveRegion="polite" className="items-center gap-2"><Text className="text-center text-muted">{live?.conversationLoading ? '正在读取聊天记录…' : live?.conversationError ? '没读到聊天记录' : offline ? '连上后可读取' : '正在连接聊天记录…'}</Text>{live && !live.conversationLoading ? <Button variant="secondary" onPress={() => void live.refreshConversation().catch((cause) => setSendError(messageOf(cause)))}><Text>重新读取</Text></Button> : null}</View> : botCanSend(reach) ? welcome.show ? null : <Starters draft={draft} project={Boolean(bot.project)} canRun={botCanSend(reach)} /> : starting ? <View role="status" className="flex-row items-center gap-1.5"><Icon as={LoaderCircle} className="text-muted" /><Text className="text-muted">{botReachCopy.starting}</Text></View> : <>
          <View className="flex-row items-center gap-1.5"><Icon as={MessageSquareOff} className="text-muted" /><Text className="text-muted">{botReachCopy.cannotReply}</Text></View>
          {reach === 'offline' || canSetUp ? <Link href={setupHref} asChild>
            <Button><Icon as={Bot} /><Text>{reach === 'offline' ? botReachCopy.viewDevice : botReachCopy.setup}</Text></Button>
          </Link> : <View className="flex-row items-center gap-1.5"><Icon as={Crown} className="size-4 text-muted" /><Text className="text-sm text-muted">{setUpOnManager(workspace.members.filter((member) => member.admin).map((member) => member.name))}</Text></View>}
        </>}
        {welcome.show ? <View className="w-full gap-3"><Text className="text-sm text-muted">{createdWelcomeLine(!offline && botCanSend(reach))}</Text><FirstCooperation draft={draft} project={Boolean(bot.project)} canRun={botCanSend(reach)} onSkip={welcome.dismiss} /></View> : null}
      </ScrollView>
    </Animated.View>}
    <RecoveryAlert top={header} />
    </View></ScreenFaces>
    <KeyboardStickyView pointerEvents={ios ? 'box-none' : undefined} style={ios ? { position: 'absolute', bottom: 0, left: 0, right: 0 } : undefined} offset={{ closed: 0, opened: insets.bottom }}>
      <View pointerEvents={ios ? 'box-none' : undefined} className={ios ? 'bg-linear-to-b from-background/0 via-background/85 to-background pt-2' : 'bg-background'} style={{ paddingBottom: insets.bottom }} onLayout={ios ? (event) => { dockHeight.value = event.nativeEvent.layout.height } : undefined}>
        {scrollButton.id === id && scrollButton.visible ? <View pointerEvents="box-none" className={ios ? 'absolute -top-13 w-full max-w-3xl self-center items-end px-4' : 'absolute -top-14 w-full max-w-3xl self-center items-end px-4'}>
          <Button variant="secondary" iconOnly className="rounded-pill bg-surface" accessibilityLabel="回到底部" onPress={toLatest}><Icon as={ArrowDown} /></Button>
        </View> : null}
        {location.kind !== 'found' ? <View className="bg-background"><View role="status" className="w-full max-w-3xl gap-2 self-center px-4 py-2"><Text className="text-sm text-muted">{location.text}</Text>{location.kind === 'failed' ? <Button variant="secondary" onPress={location.retry}><Text>{conversationCopy.relocateRecord}</Text></Button> : null}</View></View> : null}
        <DraftComposer draft={draft} attachmentScope={JSON.stringify([workspace.networkId, id, inputTargetKey(inputTarget)])}
          sendMode={workspace.mainSendMode ?? (chat ? { kind: 'full' } : { kind: 'blocked', reason: '尚未完成首读' })} targetKind={inputTarget.kind}
          blocked={blocked} sending={sendingScope === draftScopeKey} onSend={send} onStop={live?.writable && (inputTarget.kind === 'bot_main' ? chat?.stoppable : targetBusy) ? () => void live.stopInputTarget({ target: targetOption.target }).catch((cause) => setSendError(messageOf(cause))) : undefined}
          targetBusy={targetBusy} placeholder={setupHint || undefined}
          above={quoting ? <QuoteBar message={quoting} botName={bot.name} onCancel={() => setQuoting(null)} /> : undefined} focusOn={quoting?.message_id ?? null}
          target={setupHint && (reach === 'offline' || canSetUp) ? <Link href={setupHref} asChild><Button variant="ghost" size="sm"><Text>{reach === 'offline' ? botReachCopy.viewDevice : botCopy.goSetup}</Text></Button></Link> : undefined}
        >
        {live?.conversationError ? <View className="gap-1"><ErrorText error={live.conversationError} /><Button variant="ghost" size="sm" onPress={() => void live.refreshConversation().catch((cause) => setSendError(messageOf(cause)))}><Text>重新读取聊天</Text></Button></View> : null}
        {offline || sendError || inputTarget.kind !== 'bot_main' ? <>
          {offline ? <OfflineBar chat className="self-center" /> : null}
          {sendError ? <ErrorText error={sendError} /> : null}
          {inputTarget.kind !== "bot_main" ? <View className="flex-row items-center gap-2 px-2">
            <Text numberOfLines={1} className="min-w-0 flex-1 text-sm text-muted">{targetOption.label}</Text>
            <Button variant="ghost" size="sm" onPress={() => { void changeTarget('main').catch((cause) => { if (currentScope.current === draftScopeKey) setSendError(messageOf(cause)) }) }}><Text>{conversationCopy.backToMain}</Text></Button>
          </View> : null}
        </> : null}
        </DraftComposer>
      </View>
    </KeyboardStickyView>
  </View>
}


function RoutineRecord({ workspace, botId, conversationId, trigger, notificationId, attachmentScope, readAttachment }: { workspace: ReturnType<typeof useLive>; botId: string; conversationId: string; trigger: string; notificationId: string | null; attachmentScope: string; readAttachment: ReadAttachment | undefined }) {
  const record = useNotificationRecord({ workspace, conversationId, target: { kind: 'routine', bot_id: botId, trigger }, notificationId })
  const bot = workspace?.bots.find((bot) => bot.bot_id === botId)
  const state = routineState(workspace?.data ?? null, trigger, Boolean(workspace?.connectionOnline && workspace.dataOrigin === 'network'))
  return <ScrollView contentInsetAdjustmentBehavior="automatic" contentContainerClassName="w-full max-w-3xl self-center gap-3 p-4 pb-32" accessibilityLabel={conversationCopy.routineRecord}>
    <Text role="heading" className="text-sm font-medium">{scheduleName(trigger, workspace?.data?.bot_settings, workspace?.data?.changes)}</Text>
    {state ? <Text role="status" className="text-sm text-muted">{state} · {conversationCopy.routineExecution}</Text> : null}
    {record.kind === 'record' ? record.content.kind === 'question' ? <QuestionCard question={record.content.question} /> : bot ? <Message message={record.content.message} bot={bot} offline={!workspace?.connectionOnline} attachmentScope={attachmentScope} readAttachment={readAttachment} /> : null : <Text role="status" className="text-sm text-muted">{!notificationId && state ? conversationCopy.unreadRoundResult : record.text}</Text>}
    {record.kind === 'failed' ? <Button variant="secondary" onPress={record.retry}><Text>{conversationCopy.rereadRecord}</Text></Button> : null}
  </ScrollView>
}
