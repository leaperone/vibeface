import { NavigationRail } from '@/components/arc/navigation'
import { Link, usePathname, type Href } from 'expo-router'
import { BellRing, Bot, ChevronRight, MessageSquare, MessagesSquare, Plus, RotateCw, Settings, ShieldAlert, Star, WifiOff, X } from 'lucide-react-native'
import { memo, useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { Alert, FlatList, Pressable, View, type FlatListProps, type ListViewToken } from 'react-native'
import Animated, { LayoutAnimationConfig } from 'react-native-reanimated'
import { useSafeAreaInsets } from 'react-native-safe-area-context'
import { withUniwind } from 'uniwind'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import { ConnectionMenu, OfflineBar, WriteStateBar } from '@/components/connection-pill'
import { RecoveryBanner } from '@/features/recovery/recovery'
import { botMood, BotFace } from '@/components/bot-face'
import { Badge, EmptyState, Skeleton } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { offlineCopy, recoveryCopy, waitingCopy } from '@vibeface/client/identity/copy.ts'
import type { Mood } from '@vibeface/client/avatar/face.ts'
import { moodLabel } from '@vibeface/client/avatar/mood.ts'
import { useWorkspace } from '@/data/context'
import { useLive, useSettingsAttention } from '@/data/live'
import { emptyHome } from '@vibeface/client/workspace/home.ts'
import { channelCopy, conversationCopy, unreadCountLabel } from '@vibeface/client/workspace/labels.ts'
import { storageOf } from '@vibeface/client/workspace/storage.ts'
import { ErrorText } from '@/components/action'
import { fadeIn, fadeOut, move } from '@/lib/motion'
import { listTime } from '@/lib/time'
import { useRun } from '@/lib/use-run'
import { cn } from '@/lib/utils'
import { mobilePlatform } from '@/platform'
import type { BotRecord, SessionDigest } from '@vibeface/client/workspace/types.ts'
import { activeSessionDigestForBot, sessionDigestPreview } from '@vibeface/client/workspace/model.ts'

// A bot lifted to the top by a new message, or rows closing over the 待处理 card, glide instead of jumping.
const Item = withUniwind(Animated.View)
const Cell: FlatListProps<BotRecord>['CellRendererComponent'] = ({ cellKey, index, item, ...props }) => <Animated.View layout={move} {...props} />
const Separator = () => <View className="ms-[76px] h-px bg-border-subtle" />
const extractBotKey = (bot: BotRecord) => bot.bot_id
const renderHomeScroll: FlatListProps<BotRecord>['renderScrollComponent'] = (props) => <KeyboardAwareScrollView {...props} bottomOffset={24} />
const notifyStorage = storageOf(mobilePlatform.storage)

/**
 * The home list: 待处理 while something waits, then every bot by its newest message. As a sidebar it draws its own title,
 * new-bot and settings buttons in place of the native header, 消息 counting what waits and leading to 待处理, and keeps the open screen's row lit.
 */
export function HomeList({ sidebar, minHeight }: { sidebar?: boolean; minHeight?: number }) {
  const workspace = useWorkspace()
  const device = useDevice()
  const pathname = usePathname()
  const insets = useSafeAreaInsets()
  const shared = useLive()
  const latest = useRef(shared)
  latest.current = shared
  useEffect(() => { void latest.current?.readWorkspaceState().catch(() => {}) }, [shared?.generation])
  // Until the first read lands an empty list is not yet known, so rows hold their place instead of 还没有 Bot.
  const empty = emptyHome({ synced: Boolean(shared?.synced), link: device.link })
  const unreadTotal = useMemo(() => Object.values(workspace.unread).reduce((sum, count) => sum + count, 0), [workspace.unread])
  const settingsAttention = useSettingsAttention()
  const bots = useMemo(
    () => [...workspace.bots].sort((a, b) => Number(workspace.primary === b.conversation_id) - Number(workspace.primary === a.conversation_id) || (b.last_message?.created_at_ms ?? -1) - (a.last_message?.created_at_ms ?? -1)),
    [workspace.bots, workspace.primary],
  )
  const now = Date.now()
  const canCreate = Boolean(shared && (shared.writable || shared.pendingBot))
  const active = (href: string) => sidebar === true && (pathname === href || pathname.startsWith(`${href}/`))
  // The sidebar swaps the open screen rather than stacking another, keeping home underneath for when the window narrows.
  const replace = sidebar === true && pathname !== '/'
  // Faces move only while their row shows; the rest hold the still pose.
  const [shown, setShown] = useState<ReadonlySet<string>>(() => new Set())
  const onViewable = useCallback(({ viewableItems }: { viewableItems: ListViewToken[] }) => {
    setShown((prev) => {
      if (prev.size === viewableItems.length && viewableItems.every((item) => prev.has(item.key))) return prev
      return new Set(viewableItems.map((item) => item.key))
    })
  }, [])
  const digests = shared?.sessionDigests
  const digestByConv = useMemo(() => {
    const map = new Map<string, SessionDigest | null>()
    if (!digests?.length) return map
    for (const bot of bots) map.set(bot.conversation_id, activeSessionDigestForBot(digests, bot.conversation_id))
    return map
  }, [bots, digests])
  // Entering animations skip the first render, so only a 待处理 card that appears later fades in.
  return <LayoutAnimationConfig skipEntering><FlatList data={bots} keyExtractor={extractBotKey} contentInsetAdjustmentBehavior="automatic" keyboardShouldPersistTaps="handled"
    renderScrollComponent={sidebar ? undefined : renderHomeScroll} contentContainerClassName={cn('px-3', sidebar ? 'grow' : 'w-full max-w-3xl self-center pb-8')}
    contentContainerStyle={sidebar ? { paddingTop: insets.top, paddingBottom: insets.bottom + 32 } : { minHeight }}
    CellRendererComponent={Cell} ItemSeparatorComponent={Separator} onViewableItemsChanged={onViewable}
    renderItem={({ item: bot }) => <BotRow bot={bot} mood={botMood(bot, workspace, shared)} primary={workspace.primary === bot.conversation_id} unread={workspace.unread[bot.conversation_id] ?? 0}
      digest={digestByConv.get(bot.conversation_id) ?? null}
      time={bot.last_message ? listTime(bot.last_message.created_at_ms, now) : undefined} active={active(`/b/${bot.bot_id}`)} replace={replace} still={!shown.has(bot.bot_id)} />}
    ListHeaderComponent={<>
    {sidebar ? <>
      <View className="min-h-16 flex-row items-center gap-2 px-4 py-3">
        <Text role="heading" className="min-w-0 flex-1 text-xl font-medium">消息</Text>
        <ConnectionMenu connection={workspace.connection} /><NewBotButton />
      </View>
      <NavigationRail items={[
        { href: '/', label: '消息', icon: MessageSquare, selected: pathname === '/', notice: <Badge count={unreadTotal} />, accessibilityLabel: unreadTotal ? `消息，${unreadCountLabel(unreadTotal)}` : undefined },
        { href: '/settings', label: '设置', icon: Settings, selected: active('/settings'), notice: settingsAttention.recovery ? <Icon as={ShieldAlert} className="size-5 text-danger" /> : <Badge count={settingsAttention.count} />, accessibilityLabel: settingsAttention.recovery ? `设置，${recoveryCopy.pending}` : settingsAttention.count ? `设置，${settingsAttention.count} 项待处理` : undefined },
      ]} />
    </> : null}
    {!active('/settings') ? <RecoveryBanner className="mx-1 mb-2 mt-1" /> : null}
    {empty === 'unreachable' && !bots.length ? null : <OfflineBar className="mx-1 mb-2 mt-1" />}
    <WriteStateBar className="mx-1 mb-2 mt-1" />
    {shared?.error ? <View className="mx-1 mb-2 gap-1">
      <ErrorText error={shared.error.text} />
      {shared.error.retry ? <Button variant="ghost" size="sm" className="self-start" onPress={shared.error.retry}><Icon as={RotateCw} /><Text>重试</Text></Button> : null}
    </View> : null}
    <Text role="heading" className="mb-1 mt-4 px-3 text-sm font-medium text-muted">Bot</Text>
    </>}
    ListEmptyComponent={empty === 'unreachable' ? <View className="flex-1 justify-center"><EmptyState icon={WifiOff} title={offlineCopy.title(workspace.connection.entry)} action={
      <Button className="min-h-11" onPress={device.retryNow}><Icon as={RotateCw} /><Text>{offlineCopy.retry}</Text></Button>} /></View>
    : empty === 'loading' ? <View accessibilityLabel="正在读取 Bot">{[0, 1, 2].map((item) => <View key={item} className="min-h-16 flex-row items-center gap-3 px-3 py-2.5">
      <Skeleton className="size-11 rounded-pill" />
      <View className="flex-1 gap-2"><Skeleton className="h-3.5 w-1/3 rounded-pill" /><Skeleton className="h-3 w-2/3 rounded-pill" /></View>
    </View>)}</View> : <View className="flex-1 justify-center"><EmptyState icon={Bot} title={conversationCopy.noBots} action={canCreate ? <Link href="/new-bot" asChild>
      <Button className="min-h-11"><Icon as={Plus} /><Text>新 Bot</Text></Button>
    </Link> : <UnavailableNewBot reason={shared ? shared.readOnlyNotice || shared.writeNotice || '正在同步，连接完成后才能新建。' : `${offlineCopy.title(workspace.connection.entry)}，连接后才能新建。`} />} /></View>}
    ListFooterComponent={<View className="pb-3"><View className="mt-4 min-h-11 flex-row items-center px-3"><Text role="heading" className="flex-1 text-sm font-medium text-muted">频道</Text>{shared?.workspaceState?.channels.length ? <Link href="/channels" replace={replace} asChild><Button variant="ghost" iconOnly accessibilityLabel={channelCopy.manage}><Icon as={Plus} className="text-muted" /></Button></Link> : null}</View>
      {(shared?.workspaceState?.channels ?? []).map((channel) => <Link key={channel.channel_id} href={`/channel/${channel.channel_id}`} replace={replace} asChild><Pressable accessibilityRole="link" accessibilityState={{ selected: active(`/channel/${channel.channel_id}`) }} className={cn('min-h-14 flex-row items-center gap-3 rounded-control px-3 py-3 active:bg-surface-muted', active(`/channel/${channel.channel_id}`) && 'bg-surface-muted')}><Icon as={MessagesSquare} className="text-muted" /><Text numberOfLines={2} className="min-w-0 flex-1 font-medium">{channel.title}</Text><Icon as={ChevronRight} className="size-4 text-muted" /></Pressable></Link>)}
      {!shared?.workspaceState?.channels.length ? <Link href="/channels" replace={replace} asChild><Pressable accessibilityRole="link" className="min-h-11 flex-row items-center gap-3 rounded-panel px-3 py-2 active:bg-surface-muted"><Icon as={MessagesSquare} className="text-muted" /><Text className="text-sm text-muted">{channelCopy.view}</Text></Pressable></Link> : null}<NotifyTip /></View>} /></LayoutAnimationConfig>
}

/** 新 Bot in a header. While a bot cannot be made it stays tappable and says why, instead of greying out without a word. */
export function NewBotButton({ className }: { className?: string }) {
  const shared = useLive()
  const { connection } = useWorkspace()
  if (shared && (shared.writable || shared.pendingBot)) return <Link href="/new-bot" asChild><Button variant="ghost" iconOnly className={className} accessibilityLabel="新 Bot"><Icon as={Plus} /></Button></Link>
  const reason = shared ? shared.readOnlyNotice || shared.writeNotice || '稍等，正在同步' : `${offlineCopy.title(connection.entry)}，连上后才能新建`
  return <Button variant="ghost" iconOnly className={cn('opacity-50', className)} accessibilityLabel="新 Bot" accessibilityState={{ disabled: true }} accessibilityHint={reason}
    onPress={() => Alert.alert('暂时不能新建 Bot', reason)}><Icon as={Plus} /></Button>
}

function UnavailableNewBot({ reason }: { reason: string }) {
  return <Text className="px-6 text-center text-sm text-muted">{reason}</Text>
}

const tipClosed = 'notify-tip-closed'

/** Until system notifications are on for this network, one closable card offers them; the system asks only after its button. Closing it hides it on every network. */
function NotifyTip() {
  const shared = useLive()
  const [closed, setClosed] = useState(() => notifyStorage.readStorage(tipClosed, false) === true)
  const { busy, error, run } = useRun()
  if (closed || !shared?.synced || shared.notificationButton.state !== 'off' || shared.notificationButton.disabled) return null
  return <Item key="notify" layout={move} entering={fadeIn} exiting={fadeOut} className="mb-2 mt-1 gap-1">
    <View className="min-h-16 flex-row flex-wrap items-center gap-3 rounded-panel border border-border bg-surface py-2.5 ps-3 pe-1">
      <View className="min-w-48 flex-1 flex-row items-center gap-3">
        <View className="size-11 items-center justify-center"><Icon as={BellRing} className="text-accent" /></View>
        <Text className="min-w-0 flex-1 font-medium" >{waitingCopy.notifyTip}</Text>
      </View>
      <View className="basis-full flex-row items-center justify-end">
        <Button size="sm" disabled={busy !== null} onPress={() => void run('notify', shared.enableNotifications)}><Text>{waitingCopy.notifyOn}</Text></Button>
        <Button variant="ghost" iconOnly accessibilityLabel="关闭" onPress={() => { notifyStorage.writeStorage(tipClosed, true); setClosed(true) }}><Icon as={X} className="text-muted" /></Button>
      </View>
    </View>
    {error ? <View className="px-3"><ErrorText error={error} /></View> : null}
  </Item>
}

const BotRow = memo(function BotRow({ bot, mood, primary, still, digest, ...row }: { bot: BotRecord; mood: Mood; primary: boolean; unread: number; digest: SessionDigest | null; time?: string; active: boolean; replace: boolean; still: boolean }) {
  const last = bot.last_message
  const preview = digest ? sessionDigestPreview(digest) : last ? `${last.role === 'user' ? '你：' : ''}${last.text}` : conversationCopy.noMessages
  return <Row {...row} href={`/b/${bot.bot_id}`} avatar={<BotFace bot={bot} mood={mood} size={44} still={still} />} name={bot.name}
    mark={primary ? <Icon as={Star} className="size-3.5 fill-muted text-muted" /> : null}
    label={[bot.name, primary ? '主 Bot' : '', moodLabel[mood]].filter(Boolean).join('，')}
    preview={preview} />
})

function Row({ href, replace, active, avatar, name, mark, label, preview, unread, time }: { href: Href; replace: boolean; active: boolean; avatar: ReactNode; name: string; mark?: ReactNode; label?: string; preview: string; unread: number; time?: string }) {
  return <Link href={href} replace={replace} asChild>
    <Pressable accessibilityLabel={label && [label, preview, time, unread ? unreadCountLabel(unread) : ''].filter(Boolean).join('，')} accessibilityState={{ selected: active }} className={cn('min-h-16 flex-row items-center gap-3 rounded-control px-4 py-4 active:bg-surface-muted', active && 'bg-surface-muted')}>
      {avatar}
      <View className="min-w-0 flex-1 gap-0.5">
        <View className="flex-row items-center gap-2">
          <View className="min-w-0 flex-1 flex-row items-center gap-1.5"><Text numberOfLines={2} className="min-w-0 shrink font-medium">{name}</Text>{mark}</View>
          {time ? <Text className={cn('text-sm', unread ? 'text-accent' : 'text-muted')} style={{ fontVariant: ['tabular-nums'] }}>{time}</Text> : null}
        </View>
        <View className="flex-row items-center gap-2">
          <Text numberOfLines={2} className={cn('min-w-0 flex-1 text-sm', unread ? 'text-foreground' : 'text-muted')}>{preview}</Text>
          <Badge count={unread} />
        </View>
      </View>
    </Pressable>
  </Link>
}
