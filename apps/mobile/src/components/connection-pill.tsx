import { PopoverPanel } from '@/components/arc/popover'
import { useRouter, usePathname } from 'expo-router'
import * as Network from 'expo-network'
import { ArrowRightLeft, Copy, LifeBuoy, LoaderCircle, Lock, Route, RotateCw, ShieldCheck, WifiOff, type LucideIcon } from 'lucide-react-native'
import { useEffect, useRef, useState } from 'react'
import { useReducedMotion } from 'react-native-reanimated'
import { Alert, Modal, Pressable, useWindowDimensions, View, type HostInstance } from 'react-native'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { connectionCapsuleLabels, warmReconnectBanner } from '@vibeface/client/lib/link.ts'
import { offlineCopy } from '@vibeface/client/identity/copy.ts'
import { connectionHops, type ConnectionHop } from '@vibeface/client/node-settings.ts'
import { unreachable } from '@vibeface/client/workspace/home.ts'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Text } from '@/components/arc/text'
import { toneText, type Tone } from '@/components/kit'
import { useWorkspace } from '@/data/context'
import { useLive } from '@/data/live'
import type { Connection } from '@/data/types'
import { diagnosticSummary, prepareConnectionDiagnosis } from '@/features/bots/connection-diagnostics'
import { usePhoneBots } from '@/features/bots/phone-context'
import { cn } from '@/lib/utils'
import { self } from '@/platform'

const looks: Record<Connection['state'], { label: string; icon: LucideIcon; tone: Tone }> = {
  connecting: { label: connectionCapsuleLabels.connecting, icon: ArrowRightLeft, tone: 'info' },
  reconnecting: { label: connectionCapsuleLabels.reconnecting, icon: LoaderCircle, tone: 'neutral' },
  syncing: { label: '同步中', icon: LoaderCircle, tone: 'info' },
  offline: { label: connectionCapsuleLabels.offline, icon: WifiOff, tone: 'neutral' },
  online: { label: connectionCapsuleLabels.online, icon: ShieldCheck, tone: 'success' },
}

const paths: Record<NonNullable<Connection['path']>, string> = { lan: connectionCapsuleLabels.lan, direct: connectionCapsuleLabels.direct, relay: connectionCapsuleLabels.relay }

/** Seconds until `at`, counted down while shown; null once it passed or with no time. */
function useSecondsUntil(at: number | null) {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (at === null) return
    setNow(Date.now())
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [at])
  return at !== null && at > now ? Math.ceil((at - now) / 1000) : null
}

/** Online says which way it goes; a reconnect waiting for its next try says when. */
const label = (connection: Connection, seconds: number | null) =>
  connection.state === 'online' && connection.path ? paths[connection.path]
  : (connection.state === 'reconnecting' || connection.state === 'offline') && seconds !== null ? `重连中，${seconds} 秒后重试`
  : looks[connection.state].label
const describe = (connection: Connection, seconds: number | null) => [connection.entry, connection.state === 'online' ? '已加密' : null, label(connection, seconds)].filter(Boolean).join(' · ')

/** As the web's connection capsule: the entry device by name, a shield once the encrypted link is up. */
function ConnectionPill({ connection }: { connection: Connection }) {
  const look = looks[connection.state]
  const seconds = useSecondsUntil(connection.retryAt)
  return <View accessible accessibilityLabel={describe(connection, seconds)} className="min-h-11 flex-row items-center gap-2 px-2 py-2">
    <Icon as={look.icon} className={cn('size-4', toneText[look.tone])} />
    <Text className="min-w-0 flex-1 text-sm">{connection.entry || label(connection, seconds)}</Text>
    {connection.entry ? <Text className="text-sm text-muted">{label(connection, seconds)}</Text> : null}
  </View>
}

function useConnectionDiagnosis(connection: Connection) {
  const router = useRouter()
  const device = useDevice()
  const { session } = useWorkspace()
  const phone = usePhoneBots()
  const path = usePathname()
  const canDiagnose = session.phase === 'ready' && ['offline', 'connecting', 'reconnecting'].includes(connection.state)
  const current = useRef(phone?.history)
  useEffect(() => {
    current.current = canDiagnose ? phone?.history : undefined
    return () => { current.current = undefined }
  }, [canDiagnose, phone?.history])

  async function startDiagnosis() {
    if (!canDiagnose) return
    const history = phone?.history
    const status = await Network.getNetworkStateAsync().catch(() => null)
    if (history !== current.current) return
    const network = !status ? '未知' : status.isConnected === false ? '无网络'
      : status.type === Network.NetworkStateType.WIFI ? 'Wi-Fi'
      : status.type === Network.NetworkStateType.CELLULAR ? '蜂窝网络' : '其他网络'
    const summary = diagnosticSummary({ connection, link: device.link, queued: device.queued, network })
    const preferred = path.startsWith('/bot/') ? path.slice(5) : undefined
    const result = prepareConnectionDiagnosis(history, summary, preferred)
    const botId = result.botId
    const open = () => {
      if (botId && history === current.current && preferred !== botId) router.push({ pathname: '/bot/[botId]', params: { botId } })
    }
    if (result.kind === 'draft') return open()
    Alert.alert('排查连接', result.advice, [
      { text: '知道了', style: 'cancel' },
      ...(connection.retryAt ? [{ text: '重试连接', onPress: device.retryNow }] : []),
      ...(botId && preferred !== botId ? [{ text: '打开对话', onPress: open }] : []),
    ])
  }

  return { canDiagnose, startDiagnosis }
}

/** The connection as a header icon tinted by state; tapping drops the full pill below it. */
export function ConnectionMenu({ connection }: { connection: Connection }) {
  const { ready } = useDevice()
  const { canDiagnose, startDiagnosis } = useConnectionDiagnosis(connection)
  const look = looks[connection.state]
  const button = useRef<HostInstance>(null)
  const window = useWindowDimensions()
  const [open, setOpen] = useState(false)
  const [tracing, setTracing] = useState(false)
  const reducedMotion = useReducedMotion()
  // Kept after closing, so the card fades out with the modal instead of vanishing under its still-present backdrop.
  const [at, setAt] = useState<{ x: number; y: number } | null>(null)
  // A rotation or resize moves the icon away from where the card was placed.
  useEffect(() => setOpen(false), [window.width, window.height])
  // A little left of and, by its padding, below the large title's first glyph, so no stroke shows past the rounded corner.
  const left = at ? Math.max(8, at.x - 8) : 0
  return <>
    <Button variant="ghost" iconOnly ref={button} onPress={() => button.current?.measureInWindow((x, y, _width, height) => { setAt({ x, y: y + height }); setTracing(false); setOpen(true) })}
      accessibilityRole="button" accessibilityLabel={`连接：${describe(connection, null)}`} className="size-11 items-center justify-center rounded-pill active:bg-surface-muted">
      <Icon as={look.icon} className={cn('size-5', toneText[look.tone])} />
    </Button>
    <Modal transparent statusBarTranslucent navigationBarTranslucent visible={open} animationType={reducedMotion ? 'none' : 'fade'} onRequestClose={() => setOpen(false)}>
      <Pressable className="absolute inset-0" onPress={() => setOpen(false)} accessibilityRole="button" accessibilityLabel="关闭" />
      {at ? <PopoverPanel style={{ position: 'absolute', left, top: at.y + 4, width: Math.min(320, window.width - left - 8) }} className="py-2">
        <ConnectionPill connection={connection} />
        {!ready ? null : tracing ? <ConnectionTrace key={ready.generation} name={connection.entry} /> : <Button variant="ghost" onPress={() => setTracing(true)}>
          <Icon as={Route} /><Text>查看连接路径</Text>
        </Button>}
        {canDiagnose ? <Button variant="ghost" onPress={() => { setOpen(false); startDiagnosis() }}>
          <Icon as={LifeBuoy} /><Text>排查连接</Text>
        </Button> : null}
      </PopoverPanel> : null}
    </Modal>
  </>
}

/** Each stop between this phone and the Node it is connected to. */
function ConnectionTrace({ name }: { name: string }) {
  const { ready, directory } = useDevice()
  const [hops, setHops] = useState<ConnectionHop[] | null>(null)
  const [failed, setFailed] = useState(false)
  useEffect(() => {
    if (!ready) return
    let live = true
    connectionHops((method, params) => ready.rpc(method, params), {
      entry: ready.entry, client: self, node: name || ready.info.name,
      nameFor: id => directory?.members.find(member => member.device_id === id)?.name,
    }).then(next => { if (live) setHops(next) }, () => { if (live) setFailed(true) })
    return () => { live = false }
  }, [ready])
  return <View className="gap-2 border-t border-border px-2 pb-2 pt-3" accessibilityLiveRegion="polite">
    <Text role="heading" className="text-sm font-medium">连接路径</Text>
    {hops ? hops.map((hop, index) => <View key={index} className="gap-1">
      {hop.via ? <Text className="text-xs text-muted">↓ {hop.via}</Text> : index ? <Text className="text-xs text-muted">↓</Text> : null}
      <Text className="text-sm">{hop.name}</Text>
      {hop.address ? <Text selectable className="font-mono text-xs text-muted">{hop.address}</Text> : null}
    </View>) : <Text role="status" className={cn('text-sm', failed ? 'text-danger' : 'text-muted')}>{failed ? '没能读取连接路径。关掉后再试一次。' : '正在读取连接路径…'}</Text>}
  </View>
}

/**
 * Once a connect attempt failed: which computer does not answer, and a retry that skips the wait. `chat`: above the
 * composer, worded as the web's; elsewhere it adds what to check.
 */
export function OfflineBar({ chat, className }: { chat?: boolean; className?: string }) {
  const device = useDevice()
  const { connection } = useWorkspace()
  const { canDiagnose, startDiagnosis } = useConnectionDiagnosis(connection)
  if (connection.state === 'reconnecting') return <View role="status" accessibilityLiveRegion="polite" className={cn('min-h-11 flex-row items-center gap-2 px-3', className)}>
    <Icon as={LoaderCircle} className="size-4 text-muted" />
    <Text className="min-w-0 flex-1 text-sm text-muted">{warmReconnectBanner(device.queued)}</Text>
  </View>
  if (!unreachable(device.link)) return null
  const title = offlineCopy.title(connection.entry)
  return <View role="status" className={cn('min-h-11 flex-row flex-wrap items-center gap-2 rounded-panel border border-border bg-surface ps-3 pe-1 py-1', className)}>
    <Icon as={WifiOff} className="size-4 text-muted" />
    <Text numberOfLines={2} className={cn('min-w-0 text-sm font-medium', chat ? 'shrink' : 'flex-1')}>{chat ? title : `${title}，${offlineCopy.hint}`}</Text>
    <Button variant="ghost" size="sm" onPress={device.retryNow}><Icon as={RotateCw} className="size-4" /><Text>{chat ? offlineCopy.retryConnect : offlineCopy.retry}</Text></Button>
    {canDiagnose ? <Button variant="ghost" size="sm" onPress={startDiagnosis}><Icon as={LifeBuoy} className="size-4" /><Text>排查连接</Text></Button> : null}
  </View>
}

/** Compact system status pill shown alongside OfflineBar when the node is read-only or has forked data conflicts. */
export function WriteStateBar({ className }: { className?: string }) {
  const shared = useLive()
  const write = shared?.writeState
  if (!write) return null
  const label = write.state === 'read_only' ? '这个节点暂时只读'
    : write.state === 'forked' ? '这个节点的数据被复制过'
    : write.conflicts.length ? '有设备的数据被复制过'
    : null
  if (!label) return null
  return <View role="status" className={cn('min-h-11 flex-row items-center gap-2 rounded-pill border border-border bg-surface px-3', className)}>
    <Icon as={write.state === 'read_only' ? Lock : Copy} className="size-4 text-warning" />
    <Text numberOfLines={2} className="min-w-0 flex-1 text-sm font-medium">{label}</Text>
  </View>
}
