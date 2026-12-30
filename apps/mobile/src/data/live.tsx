import { BotsProvider } from '@vibeface/client/bots-context.tsx'
import type { DisplayScope, Tabs } from '@vibeface/client/identity/context.tsx'
import { decodeLastSeen, displayLastSeen, projectLastSeen } from './last-seen'
import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import * as Notifications from 'expo-notifications'
import { chatTimeline, firstUnread, mergedOutcomes, sameReplyText, streamReplaced } from '@vibeface/client/chat/timeline.ts'
import { accessOf } from '@vibeface/client/identity/access.ts'
import { DeviceProvider, useDevice } from '@vibeface/client/identity/context.tsx'
import { entryAddress, messageOf } from '@vibeface/client/lib/node.ts'
import { connectionPath } from '@vibeface/client/lib/entrances.ts'
import { warmReconnect } from '@vibeface/client/lib/link.ts'
import { outboxCorruptNotice } from '@vibeface/client/lib/outbox.ts'
import { WorkspaceProvider as SharedWorkspace, useWorkspace as useShared } from '@vibeface/client/workspace/context.tsx'
import { inputSequences, queueLocalMainMessage } from '@vibeface/client/workspace/local-message-queue.ts'
import { botCopy } from '@vibeface/client/workspace/bot-settings.ts'
import { mainConversationAttention } from '@vibeface/client/workspace/home.ts'
import { openJoins } from '@vibeface/client/workspace/inbox.ts'
import { addressName, deviceOnline, entryLabel, queueMainTextRefusal } from '@vibeface/client/workspace/labels.ts'
import { botReadiness, parsePendingMessage } from '@vibeface/client/workspace/model.ts'
import { latestAssistantTime, pendingOnTheWay, presenceTicks, replyConnection, replyPresence } from '@vibeface/client/chat/presence.ts'
import type { PendingMessage } from '@vibeface/client/chat/types.ts'
import { useNow } from '@vibeface/client/workspace/elapsed.ts'
import { notificationBadgeCount, notificationPreferences, notificationUnreadCounts, watchNotificationPreferences } from '@vibeface/client/workspace/system-notifications.ts'
import { networkKey, storageOf } from '@vibeface/client/workspace/storage.ts'
import { awaitsAnswer, foldAnswers } from '@vibeface/client/workspace/questions.ts'
import { mobilePlatform } from '@/platform'
import { remoteNotifications } from '@/platform/remote-notifications'
import { cachedConversation, localConversations, pendingOnlyConversation } from './cached'
import { WorkspaceProvider } from './context'
import type { ChatMessage, Connection, Conversation, MainSendMode, Member, Session, Workspace, WorkspaceActions } from './types'
import { inJobGroup, type InputTarget } from '@vibeface/client/workspace/types.ts'
import { useRouter } from 'expo-router'

const empty = { networkId: null, deviceId: null, bots: [], primary: null, unread: {}, questions: [], members: [], conversations: {} }
const tabListeners = new Set<Parameters<Tabs['listen']>[0]>()
// SharedWorkspace.tabs.post stays a no-op on single-tab mobile (matching BroadcastChannel's non-self-delivery contract).
const localTabs: Tabs = {
  leader: () => true,
  post() {},
  listen(listener) { tabListeners.add(listener); return () => { tabListeners.delete(listener) } },
}
function notifyLiveOutbox(networkId: string) {
  for (const listener of [...tabListeners]) listener({ type: 'outbox', networkId })
}
const corruptNotice = () => {
  const notice: string = outboxCorruptNotice
  return notice && notice !== 'outboxCorruptNotice'
    ? notice
    : '本地待确认记录损坏，已暂停发送。请保留应用数据以恢复原记录。'
}
const isOutboxCorrupt = (cause: unknown): cause is Error => cause instanceof Error && cause.name === 'OutboxCorruptError'
function orderedPendingMessages(items: Awaited<ReturnType<typeof mobilePlatform.outbox.all>>, prefix: string): PendingMessage[] {
  return items
    .filter((item) => item.key.startsWith(prefix) && item.method === 'message')
    .map(parsePendingMessage)
    .sort((a, b) => a.created_at_ms - b.created_at_ms || a.sequence - b.sequence)
}

const { readStorage, writeStorage } = storageOf(mobilePlatform.storage)
function lastSeen(scope: DisplayScope | null) {
  const cached = decodeLastSeen(readStorage('last-seen', null), scope)
  return cached && displayLastSeen(cached)
}

type Shared = ReturnType<typeof useShared>
type ChatVisit = { id: string; workspace: Shared; started: boolean }
const SharedContext = createContext<Shared | null>(null)

/** The shared workspace while a member connection is up, for screens that call its actions directly; null before that. */
export const useLive = () => useContext(SharedContext)

/** 设置页待处理的全局安全与设备事项：待生效恢复、更换恢复密码提示、新设备加入请求。 */
export function useSettingsAttention(): { recovery: boolean; count: number } {
  const device = useDevice()
  const recovery = Boolean(device.pendingRecovery)
  const count = openJoins(device).length + Number(recovery) + Number(device.rotateHint)
  return { recovery, count }
}

/** The real network behind the screens: the shared device and workspace providers, reshaped for `useWorkspace`. */
export function LiveWorkspace({ children }: { children: ReactNode }) {
  // A factory reset remounts everything below, back to the welcome page.
  const [run, setRun] = useState(0)
  return (
    <DeviceProvider key={run} platform={mobilePlatform} restart={() => setRun((count) => count + 1)}>
      <BotSession>{children}</BotSession>
    </DeviceProvider>
  )
}

// Keep pending receipts through a transport loss, but never across device identities.
function BotSession({ children }: { children: ReactNode }) {
  const { identity } = useDevice()
  return <BotsProvider key={identity?.deviceId}><Device>{children}</Device></BotsProvider>
}

function useConnection(): { session: Session; connection: Connection } {
  const device = useDevice()
  const access = accessOf({ ready: Boolean(device.ready), phase: device.phase, joining: Boolean(device.joining), savedEntries: device.entries.length, invitation: false, offlineRetryMs: null })
  // A recovery still waiting, or one whose new file is not confirmed as saved yet, holds the phone on the join screen.
  const sessionPhase: Session['phase'] = device.recovery || device.ready && device.recovered ? 'unjoined'
    : access.kind === 'member' || access.kind === 'resuming' || access.kind === 'loading' && device.entries.length ? 'ready'
    : device.joining ? 'joining'
    : 'unjoined'
  const joiningCode = sessionPhase === 'joining' ? device.joining?.code ?? null : null
  const joiningAdmin = sessionPhase === 'joining' ? device.joining?.admin ?? '' : ''
  const session = useMemo<Session>(() => sessionPhase === 'joining'
    ? { phase: 'joining', code: joiningCode, admin: joiningAdmin }
    : { phase: sessionPhase }, [sessionPhase, joiningCode, joiningAdmin])
  const { link } = device
  const entry = device.ready?.entry ?? device.entry
  const name = device.ready ? entryLabel({ joined: device.ready.principal.source === 'membership', directory: device.directory, entryId: device.ready.entry.device_id, ownName: device.ready.info.name, address: entryAddress(device.ready.entry) })
    : entry ? device.entryName(entry) || addressName(entryAddress(entry)) : ''
  const recovering = warmReconnect(device)
  const state: Connection['state'] = recovering ? 'reconnecting' : name === null ? 'connecting' : link.kind === 'online' ? (link.catchingUp ? 'syncing' : 'online') : link.kind === 'offline' ? 'offline' : 'connecting'
  const entryName = name ?? ''
  const path = device.ready ? connectionPath(device.ready.entry, device.entrances) : null
  const connection = useMemo<Connection>(() => ({ state, entry: entryName, path, retryAt: device.retryAt }), [state, entryName, path, device.retryAt])
  return { session, connection }
}

export function useOpenNotificationConversation() {
  const router = useRouter()
  const routerRef = useRef(router)
  useEffect(() => { routerRef.current = router }, [router])
  return useCallback((id: string, target?: InputTarget, focus?: string, notificationId?: string) => {
    if (target?.kind === 'task' || target?.kind === 'channel_task') routerRef.current.push({ pathname: '/task/[taskId]', params: { taskId: target.task_id, ...(focus ? { message: focus } : {}) } })
    else if (target?.kind === 'channel_member') routerRef.current.push({ pathname: '/channel/[channelId]', params: { channelId: target.channel_id, ...(focus ? { message: focus } : {}) } })
    else routerRef.current.push({ pathname: '/', params: { conversation: id, ...(focus ? { message: focus } : {}), ...(notificationId ? { notification: notificationId } : {}), ...(target?.kind === 'work' ? { work: target.work_id } : target?.kind === 'routine' ? { routine: target.trigger } : {}) } })
  }, [])
}

type LiveBridgeState = {
  ready: NonNullable<ReturnType<typeof useDevice>['ready']>
  shared: Shared
  workspace: Workspace
}

function Device({ children }: { children: ReactNode }) {
  const openConversation = useOpenNotificationConversation()
  const { ready, displayScope } = useDevice()
  const scope = ready?.principal ?? displayScope
  const scopeKey = scope ? `${scope.network_id}:${scope.device_id}` : null
  const [live, publish] = useState<LiveBridgeState | null>(null)
  const offline = useOfflineWorkspace(!ready)
  const active = live?.ready === ready ? live : null

  // Publishing a snapshot must not render its producer again. Only the connection owns that subtree.
  const source = useMemo(() => ready && (
    <SharedWorkspace key={`live:${scopeKey}`} platform={mobilePlatform} connection={ready} tabs={localTabs} openConversation={openConversation}>
      <LiveBridge ready={ready} onPublish={publish} />
    </SharedWorkspace>
  ), [ready, scopeKey, openConversation])
  return (
    <SharedContext.Provider value={active?.shared ?? null}>
      {source}
      <WorkspaceProvider key={scopeKey} value={active?.workspace ?? offline}>{children}</WorkspaceProvider>
    </SharedContext.Provider>
  )
}

function lazyConversations(
  scope: { networkId: string; deviceId: string } | null,
  overrides: Record<string, Conversation>,
  pending: readonly PendingMessage[],
  blocked: string | null = '本地记录可查看，连上并同步后继续发送。',
): Record<string, Conversation> {
  const materialized = new Map<string, Conversation>(Object.entries(overrides))
  const read = (id: string): Conversation | undefined => {
    if (materialized.has(id)) return materialized.get(id)
    if (!scope || !scope.networkId || !scope.deviceId) return undefined
    const record = localConversations.read({ networkId: scope.networkId, deviceId: scope.deviceId, conversationId: id })
    const value = record ? cachedConversation(record, pending, blocked) : pendingOnlyConversation(id, pending, blocked)
    if (!value) return undefined
    materialized.set(id, value)
    return value
  }
  const allKeys = () => {
    const keys = new Set(materialized.keys())
    if (scope && scope.networkId && scope.deviceId) {
      for (const id of localConversations.keys({ networkId: scope.networkId, deviceId: scope.deviceId })) keys.add(id)
      for (const item of pending) if (item.target.kind === 'bot_main') keys.add(item.conversation_id)
    }
    return [...keys]
  }
  return new Proxy({} as Record<string, Conversation>, {
    get(_target, prop) {
      return typeof prop === 'string' ? read(prop) : undefined
    },
    has(_target, prop) {
      if (typeof prop !== 'string') return false
      if (materialized.has(prop)) return true
      if (!scope || !scope.networkId || !scope.deviceId) return false
      return localConversations.keys({ networkId: scope.networkId, deviceId: scope.deviceId }).includes(prop)
        || pending.some((item) => item.conversation_id === prop && item.target.kind === 'bot_main')
    },
    ownKeys() {
      return allKeys()
    },
    getOwnPropertyDescriptor(_target, prop) {
      if (typeof prop !== 'string') return undefined
      const value = read(prop)
      return value ? { configurable: true, enumerable: true, value } : undefined
    },
  })
}

/** Before a member connection: joining, or resuming saved credentials. */
function useOfflineWorkspace(active: boolean): Workspace {
  const device = useDevice()
  const { session, connection } = useConnection()
  const scope = device.ready
    ? { network_id: device.ready.principal.network_id, device_id: device.ready.principal.device_id, entry_device_id: device.ready.entry.device_id }
    : device.displayScope ?? null
  const seen = useMemo(() => session.phase === 'ready' ? lastSeen(scope) : null, [session.phase, scope?.network_id, scope?.device_id, scope?.entry_device_id])
  const scopeKey = JSON.stringify(scope)
  const [pendingState, setPendingState] = useState<{ key: string; items: PendingMessage[]; error: string }>({ key: '', items: [], error: '' })
  const pending = pendingState.key === scopeKey ? pendingState.items : []
  const pendingError = pendingState.key === scopeKey ? pendingState.error : ''
  const mounted = useRef(true)
  useEffect(() => {
    mounted.current = true
    return () => { mounted.current = false }
  }, [])
  useEffect(() => {
    if (!active) return
    let live = true
    if (!seen || !scope) { setPendingState({ key: scopeKey, items: [], error: '' }); return }
    const prefix = `${scope.network_id}.${scope.device_id}:`
    const stopWatch = mobilePlatform.outbox.watch?.(() => {
      if (!live) return
      try { mobilePlatform.outbox.guard?.() } catch { setPendingState({ key: scopeKey, items: [], error: corruptNotice() }) }
    })
    void mobilePlatform.outbox.all().then((items) => {
      if (typeof inputSequences === 'function') {
        inputSequences(readStorage(networkKey(`input-sequences.${scope.device_id}`, scope.network_id), {}, true))
      }
      const messages = orderedPendingMessages(items, prefix)
      if (live) setPendingState({ key: scopeKey, items: messages, error: '' })
    }).catch((cause) => { if (live) setPendingState({ key: scopeKey, items: [], error: isOutboxCorrupt(cause) ? corruptNotice() : messageOf(cause, '读取本地待发消息') }) })
    return () => { live = false; stopWatch?.() }
  }, [active, seen, scopeKey])
  const unavailable = device.phase === 'removed' || device.phase === 'key_lost' || device.phase === 'erasing' || device.phase === 'erase_failed' || device.phase === 'blocked'
  const pendingReady = pendingState.key === scopeKey && !pendingState.error
  const canQueueOffline = active && session.phase === 'ready' && !unavailable && Boolean(scope && seen && device.identity?.deviceId === scope.device_id) && pendingReady
  const mainSendMode = useMemo<MainSendMode>(() => (
    canQueueOffline
      ? { kind: 'queue_main_text', reason: 'offline' }
      : { kind: 'blocked', reason: pendingError || '还没连上' }
  ), [canQueueOffline, pendingError])
  const blocked = mainSendMode.kind === 'blocked' ? mainSendMode.reason : null
  const conversations = useMemo(
    () => lazyConversations(seen && scope ? { networkId: scope.network_id, deviceId: scope.device_id } : null, {}, pending, blocked),
    [seen, scopeKey, pending, blocked],
  )
  const gone = device.phase === 'removed' || session.phase === 'joining'
  const generation = device.connectionGeneration()
  useEffect(() => { if (active && gone && device.connectionGeneration() === generation) writeStorage('last-seen', null) }, [active, gone, generation])
  const latestOffline = useRef({ canQueueOffline, scope, seen, scopeKey, pendingError, device })
  latestOffline.current = { canQueueOffline, scope, seen, scopeKey, pendingError, device }
  const actions = useMemo<WorkspaceActions>(() => ({
    join: device.join,
    cancelJoin: device.cancelJoin,
    open: () => () => {},
    async send(id, text, attachments, options) {
      const state = latestOffline.current
      if (!state.canQueueOffline || !state.scope || !state.seen) throw new Error(state.pendingError || '还没连上')
      const bot = state.seen.bots.find((item) => item.conversation_id === id)
      if (!bot) throw new Error('原对话尚未读取，请重新连接后发送。')
      const refusal = queueMainTextRefusal({
        hasFiles: attachments.length > 0,
        intent: options?.intent,
        otherTarget: Boolean(options?.target && (options.target.kind !== 'bot_main' || options.target.bot_id !== bot.bot_id)),
      })
      if (refusal) throw new Error(refusal)
      const activeScope = state.scope
      const activeScopeKey = state.scopeKey
      let queued: PendingMessage
      try {
        queued = await queueLocalMainMessage({
          platform: mobilePlatform,
          networkId: activeScope.network_id,
          clientId: activeScope.device_id,
          conversationId: id,
          botId: bot.bot_id,
          text,
          quotes: options?.quotes,
          guard: () => {
            const current = latestOffline.current
            if (!mounted.current || current.device.ready || current.scopeKey !== activeScopeKey || !current.canQueueOffline) {
              throw new Error('设备状态已变化，输入仍留在编辑器。')
            }
          },
          onPrepared: options?.onPrepared,
        })
      } catch (cause) {
        if (isOutboxCorrupt(cause) && mounted.current && latestOffline.current.scopeKey === activeScopeKey) {
          setPendingState({ key: activeScopeKey, items: [], error: corruptNotice() })
        }
        throw cause
      }
      notifyLiveOutbox(activeScope.network_id)
      const prefix = `${activeScope.network_id}.${activeScope.device_id}:`
      try {
        const items = await mobilePlatform.outbox.all()
        const messages = orderedPendingMessages(items, prefix)
        if (mounted.current && latestOffline.current.scopeKey === activeScopeKey) setPendingState({ key: activeScopeKey, items: messages, error: '' })
      } catch (cause) {
        if (mounted.current && latestOffline.current.scopeKey === activeScopeKey) setPendingState({ key: activeScopeKey, items: [], error: isOutboxCorrupt(cause) ? corruptNotice() : messageOf(cause, '读取本地待发消息') })
      }
      options?.onSaved?.(queued)
    },
    answer: async () => { throw new Error('还没连上') },
    leave: device.leave,
  }), [device.join, device.cancelJoin, device.leave])
  // The entry it last reached is the one that does not answer now, so it alone shows as offline.
  const kept = useMemo(
    () => (seen ? { bots: seen.bots, primary: seen.primary, members: seen.members.map((member) => member.entry ? { ...member, online: false } : member) } : null),
    [seen],
  )
  const offlineConnection = useMemo<Connection>(
    () => ({ ...connection, entry: connection.entry || seen?.entry || '' }),
    [connection, seen?.entry],
  )
  return useMemo<Workspace>(() => ({
    ...empty,
    ...(kept ?? {}),
    networkId: scope?.network_id ?? null,
    deviceId: scope?.device_id ?? null,
    mainSendMode,
    conversations,
    session,
    connection: offlineConnection,
    actions,
  }), [kept, scope?.network_id, scope?.device_id, mainSendMode, conversations, session, offlineConnection, actions])
}

function LiveBridge({ ready, onPublish }: {
  ready: LiveBridgeState['ready']
  onPublish: (next: LiveBridgeState | null) => void
}) {
  const device = useDevice()
  const shared = useShared()
  const { session, connection } = useConnection()
  const latest = useRef(shared)
  latest.current = shared
  const me = device.identity?.deviceId
  const networkId = device.ready?.principal.network_id ?? ''
  const { data, conversationId, nodes, questions, notifications, answered } = shared
  // Until the first read lands the list keeps what the phone last saw instead of going blank.
  const scope = device.displayScope
  const seen = useMemo(() => lastSeen(scope), [scope?.network_id, scope?.device_id, scope?.entry_device_id, device.phase])
  const seenRef = useRef(seen)
  seenRef.current = seen
  const mainSendMode = useMemo<MainSendMode>(() => (
    shared.canSaveMessages
      ? { kind: 'full' }
      : shared.canQueueLocalMainMessages
        ? { kind: 'queue_main_text', reason: 'syncing' }
        : { kind: 'blocked', reason: shared.readOnlyNotice || shared.writeNotice || '尚未完成首读' }
  ), [shared.canSaveMessages, shared.canQueueLocalMainMessages, shared.readOnlyNotice, shared.writeNotice])
  const mainBlocked = mainSendMode.kind === 'blocked' ? mainSendMode.reason : null

  const dataMessageById = useMemo(() => {
    const map = new Map<string, NonNullable<typeof data>['messages'][number]>()
    if (data) for (const message of data.messages) map.set(message.message_id, message)
    return map
  }, [data])
  // Live progress re-renders this far more often than the conversation itself changes.
  // A presence phase turns on this clock: a sent message stops counting as on its way, a heard turn starts counting as quiet.
  // Only what the clock alone can change keeps it running, so a long queue hold does not re-render the workspace every few seconds.
  // It only redraws: each render reads the time itself, so a reading taken while the clock was off never decides a phase.
  const awaited = data?.messages.at(-1)
  const mainPending = useMemo(
    () => conversationId ? shared.pendingMessages.filter((item) => item.conversation_id === conversationId && item.target.kind === 'bot_main') : [],
    [conversationId, shared.pendingMessages],
  )
  const onTheWay = useMemo(() => data ? pendingOnTheWay(mainPending, data.messages) : [], [data, mainPending])
  const latestAssistantAt = useMemo(() => latestAssistantTime(data?.messages), [data?.messages])
  const sentAt = (id: string) => dataMessageById.get(id)?.created_at_ms
  const presenceTick = useNow(5000, Boolean(data && shared.dataOrigin === 'network' && conversationId && presenceTicks({
    conversationId, pending: onTheWay, newestSent: awaited?.role === 'user' && !awaited.answers ? awaited : null,
    jobs: data.scheduler?.jobs ?? [], progress: shared.liveProgress, works: data.works, latestAssistantAt, sentAt, now: Date.now(),
  })))
  const shown = useMemo(() => {
    if (!data || shared.dataOrigin !== 'network') return null
    // An answer is a user message, shown inside its question instead of as a bubble, as on the web.
    const jobs = data.scheduler?.jobs ?? []
    const timeline = chatTimeline(data.messages, data.questions, mergedOutcomes(jobs))
    const folded = foldAnswers(data.messages, data.questions)
    let failureDetails: Map<string, string> | null = null
    for (const job of jobs) {
      if (job.reply_message_id && job.failure?.detail) {
        failureDetails ??= new Map()
        if (!failureDetails.has(job.reply_message_id)) failureDetails.set(job.reply_message_id, job.failure.detail)
      }
    }
    const baseMessages: ChatMessage[] = failureDetails
      ? timeline.messages.map((message) => {
          const detail = message.status === 'failed' ? failureDetails.get(message.message_id) : undefined
          return detail ? { ...message, detail } : message
        })
      : timeline.messages
    return { timeline, folded, baseMessages }
  }, [data, shared.dataOrigin])

  const activeOverrides = useMemo<Record<string, Conversation>>(() => {
    if (!data || !conversationId) return {}
    if (shared.dataOrigin === 'cache') {
      const savedAt = localConversations.read({ networkId, deviceId: me ?? '', conversationId })?.savedAt ?? Date.now()
      return { [conversationId]: cachedConversation({ networkId, deviceId: me ?? '', conversationId, savedAt, payload: data }, shared.pendingMessages, mainBlocked) }
    }
    if (!shown) return {}
    const { timeline, folded, baseMessages } = shown
    const jobs = data.scheduler?.jobs ?? []
    // A streamed reply gives way once its job ends, or as soon as the history's newest message is the reply it was
    // streaming, which can land a frame or two before the job names it.
    const newest = data.messages.at(-1)
    // Either side may be ahead by the last few characters, so one being the start of the other is the same reply.
    // A message still on its way means the newest in the history is the last turn's reply, not this one's.
    const unsentPending = mainPending.filter((item) => !dataMessageById.has(item.message_id))
    const sending = unsentPending.length > 0
    const landed = (text: string) => !sending && newest?.role === 'assistant' && sameReplyText(newest.text, text)
    const streamed = shared.liveProgress.filter((progress): progress is Extract<typeof progress, { kind: 'manager' }> => progress.kind === 'manager' && progress.conversation_id === conversationId && Boolean(progress.text))
    const handedOver = streamed.some((progress) => landed(progress.text))
    const live = streamed.find((progress) => !landed(progress.text) && !streamReplaced(jobs, data.messages, progress.trigger))
    const liveTrigger = live && (jobs.find((job) => job.trigger === live.trigger)?.message_id ?? (sending ? mainPending.at(-1)?.message_id : data.messages.findLast((message) => message.role === 'user')?.message_id))
    const unread = firstUnread(timeline, shared.fresh, (question) => awaitsAnswer(question, answered, folded.answers) && shared.fresh.has(`question:${question.question_id}`))
    const needsExtra = shared.interrupted.length > 0 || unsentPending.length > 0 || Boolean(live)
    const messages: ChatMessage[] = needsExtra ? [...baseMessages] : baseMessages
    if (needsExtra) {
      const now = Date.now()
      for (const reply of shared.interrupted) messages.push({ message_id: `interrupted:${reply.trigger}`, event_hash: `interrupted:${reply.trigger}`, role: 'assistant', text: reply.text, created_at_ms: now, state: 'interrupted' })
      for (const item of unsentPending) messages.push({ message_id: item.message_id, event_hash: item.message_id, role: 'user', text: item.text, created_at_ms: item.created_at_ms, state: 'sending', ...(item.quotes ? { quotes: item.quotes } : {}) })
      if (live) messages.push({ message_id: `live:${live.key}`, event_hash: `live:${live.key}`, role: 'assistant', text: live.text, created_at_ms: now, state: 'streaming', in_reply_to: liveTrigger })
    }
    const stopJob = jobs.find((job) => data.scheduler?.capabilities?.cancel === true && inJobGroup('stoppable', job.state))
    const renderedIds = needsExtra ? new Set(messages.map((m) => m.message_id)) : dataMessageById
    return {
      [conversationId]: {
        origin: { kind: 'network' },
        messages, before: timeline.before, rest: timeline.rest, answers: folded.answers, hidden: folded.hidden,
        unread: unread ? 'question_id' in unread ? `q:${unread.question_id}` : unread.message_id : null,
        // A finished job whose reply has not synced yet still counts, so the activity row hands over to the reply instead of
        // vanishing a frame early; its trigger being shown, even still sending, means the newer reply is on its way, not paged out.
        replying: Boolean(live) || !handedOver && jobs.some((job) => inJobGroup('unfinished', job.state) && !(job.reply_message_id && dataMessageById.has(job.reply_message_id))
          || inJobGroup('produced', job.state) && job.reply_message_id && job.message_id
          && !dataMessageById.has(job.reply_message_id) && renderedIds.has(job.message_id)),
        // As on the web: a question waiting on the person is the status, and a reply already shown ends the wait.
        presence: handedOver || data.questions.some((question) => awaitsAnswer(question, answered, folded.answers)) ? null : replyPresence({
          conversationId, pending: onTheWay,
          newestSent: newest?.role === 'user' && !newest.answers ? newest : null, jobs, progress: shared.liveProgress,
          works: data.works, latestAssistantAt, sentAt: (id: string) => dataMessageById.get(id)?.created_at_ms, now: Date.now(),
          connection: replyConnection(shared.connectionOnline, data.scheduler?.remote?.reachable),
        }),
        stoppable: Boolean(stopJob && shared.writable),
        blocked: mainBlocked,
      },
    }
  }, [data, dataMessageById, conversationId, shared.dataOrigin, shared.pendingMessages, shared.liveProgress, shared.fresh, shared.interrupted, shared.connectionOnline, shared.writable, mainBlocked, shown, mainPending, onTheWay, latestAssistantAt, answered, networkId, me, presenceTick])

  const conversations = useMemo(
    () => lazyConversations(networkId && me ? { networkId, deviceId: me } : null, activeOverrides, shared.pendingMessages, mainBlocked),
    [networkId, me, activeOverrides, shared.pendingMessages, mainBlocked],
  )
  const unread = useMemo(() => mainConversationAttention({
    bots: shared.bots, notifications, questions, ignoredNotifications: shared.ignoredNotifications, answered,
    includeSessionNotifications: false,
  }).unread, [shared.bots, notifications, questions, shared.ignoredNotifications, answered])

  const entryDeviceId = device.ready?.entry.device_id
  const directory = useMemo<Member[]>(() => {
    const nodeById = new Map(nodes.map((item) => [item.device_id, item]))
    return (device.directory?.members ?? []).map((member) => {
      const node = nodeById.get(member.device_id), entry = member.device_id === entryDeviceId
      return {
        device_id: member.device_id, name: member.name, kind: member.kind === 'node' ? 'node' : 'client', admin: member.manage,
        online: deviceOnline(member.kind, node, entry, shared.connectionOnline, member.device_id === me),
        current: member.device_id === me, entry, bot: botReadiness(node),
      }
    })
  }, [device.directory?.members, nodes, entryDeviceId, shared.connectionOnline, me])

  const select = async (id: string) => {
    const workspace = latest.current
    const bot = workspace.bots.find((item) => item.conversation_id === id)
    if (!bot) throw new Error(botCopy.notFound)
    if (workspace.conversationId !== id) await workspace.selectBot(bot)
  }
  const focused = useRef<ChatVisit | null>(null)
  const currentVisit = (visit: ChatVisit) => focused.current === visit && visit.workspace.isCurrent() && latest.current.generation === visit.workspace.generation
  const activate = async (visit: ChatVisit) => {
    if (!currentVisit(visit) || visit.started || !latest.current.bots.some((bot) => bot.conversation_id === visit.id)) return
    visit.started = true
    try {
      await select(visit.id)
      if (currentVisit(visit)) latest.current.setView('chat')
    } catch { visit.started = false }
  }
  // A kept route waits for its Bot; it cannot expose the previous selection as a visible chat.
  useEffect(() => {
    if (focused.current) void activate(focused.current)
  }, [shared.bots, shared.generation])
  const actions = useMemo<WorkspaceActions>(() => {
    return {
      join: device.join,
      cancelJoin: device.cancelJoin,
      open(id) {
        const workspace = latest.current
        if (!workspace.isCurrent()) return () => {}
        const visit = { id, workspace, started: false }
        focused.current = visit
        workspace.setView('other')
        void activate(visit)
        return () => {
          if (focused.current !== visit) return
          focused.current = null
          if (workspace.isCurrent() && latest.current.generation === workspace.generation) latest.current.setView('other')
        }
      },
      async send(id, text, attachments, options) {
        const workspace = latest.current
        if (workspace.canSaveMessages) {
          const bot = workspace.bots.find((item) => item.conversation_id === id)
          if (!bot || !workspace.isCurrent()) throw new Error('原对话尚未读取，请重新连接后发送。')
          await workspace.sendMessage(text, attachments.map((file) => ({ name: file.name, arrayBuffer: file.arrayBuffer })), undefined, { ...options, conversation_id: id, target: options?.target ?? { kind: 'bot_main', bot_id: bot.bot_id } })
          return
        }
        if (workspace.canQueueLocalMainMessages) {
          const bot = workspace.bots.find((item) => item.conversation_id === id) ?? seenRef.current?.bots.find((item) => item.conversation_id === id)
          if (!bot || !workspace.isCurrent()) throw new Error('原对话尚未读取，请重新连接后发送。')
          const refusal = queueMainTextRefusal({
            hasFiles: attachments.length > 0,
            intent: options?.intent,
            otherTarget: Boolean(options?.target && (options.target.kind !== 'bot_main' || options.target.bot_id !== bot.bot_id)),
          })
          if (refusal) throw new Error(refusal)
          await workspace.queueLocalMainMessage({ conversation_id: id, bot_id: bot.bot_id, text, quotes: options?.quotes, onPrepared: options?.onPrepared, onSaved: options?.onSaved })
          return
        }
        throw new Error(workspace.readOnlyNotice || workspace.writeNotice || '原对话尚未读取，请重新连接后发送。')
      },
      answer: (question, text) => latest.current.answer(question, text),
      leave: device.leave,
    }
  }, [device.join, device.cancelJoin, device.leave])

  const fresh = shared.synced || shared.bots.length > 0
  const bots = fresh || !seen ? shared.bots : seen.bots, primary = fresh || !seen ? shared.primary : seen.primary
  const members = device.directory || !seen ? directory : seen.members
  const generation = ready.generation
  const { snapshot, record } = useMemo(() => {
    const next = scope && me === scope.device_id && shared.synced && device.directory && ready.isCurrent()
      ? projectLastSeen(scope, connection.entry, shared.bots, shared.primary, directory)
      : null
    return { snapshot: next, record: next && JSON.stringify(next) }
  }, [scope, me, shared.synced, device.directory, ready, connection.entry, shared.bots, shared.primary, directory])
  useEffect(() => {
    if (snapshot && ready.isCurrent() && ready.generation === generation && ready.principal.network_id === snapshot.network_id && ready.principal.device_id === snapshot.device_id && ready.entry.device_id === snapshot.entry_device_id) writeStorage('last-seen', snapshot)
  }, [record, ready, generation])
  useEffect(() => {
    const sync = () => { if (ready.isCurrent()) void remoteNotifications.sync(ready, notificationPreferences(mobilePlatform.storage, ready.principal.network_id).read()) }
    sync()
    const stopForeground = mobilePlatform.onForeground(sync)
    const tokens = Notifications.addPushTokenListener(sync)
    return () => { stopForeground(); tokens.remove() }
  }, [ready, shared.generation])
  const { badgeUnread, unreadVersion } = useMemo(() => {
    const counts = notificationUnreadCounts(notifications)
    return { badgeUnread: counts, unreadVersion: JSON.stringify(counts) }
  }, [notifications])
  useEffect(() => {
    if (!shared.synced) return
    const update = () => {
      const preferences = notificationPreferences(mobilePlatform.storage, networkId).read()
      void Notifications.setBadgeCountAsync(notificationBadgeCount(badgeUnread, preferences)).catch(() => {})
    }
    update()
    return watchNotificationPreferences(networkId, update)
  }, [shared.synced, networkId, unreadVersion])

  const liveConnection = useMemo<Connection>(() => ({
    ...connection,
    state: connection.state === 'online' && (shared.readPending || shared.writeState.state === 'aligning') ? 'syncing' : connection.state,
    entry: connection.entry || seen?.entry || '',
  }), [connection, shared.readPending, shared.writeState.state, seen?.entry])
  const value = useMemo<Workspace>(() => ({
    networkId, deviceId: me ?? null, session, connection: liveConnection, mainSendMode, bots, primary, unread, questions, members, conversations, actions,
  }), [networkId, me, session, liveConnection, mainSendMode, bots, primary, unread, questions, members, conversations, actions])
  useEffect(() => {
    onPublish({ ready, shared, workspace: value })
  }, [ready, shared, value, onPublish])
  useEffect(() => () => onPublish(null), [onPublish])
  return null
}
