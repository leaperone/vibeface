import * as Clipboard from 'expo-clipboard'
import { openURL, useLinkingURL } from 'expo-linking'
import { ArchiveRestore, Camera, ClipboardPaste, ExternalLink, Hourglass, Laptop, Link2, RotateCcw, ShieldAlert, X } from 'lucide-react-native'
import { humanError, spentInvite, spentInviteText } from '@vibeface/client/lib/errors.ts'
import { useEffect, useState } from 'react'
import { Pressable, View } from 'react-native'
import { KeyboardAwareScrollView } from 'react-native-keyboard-controller'
import Animated from 'react-native-reanimated'
import { SafeAreaView } from 'react-native-safe-area-context'
import Svg, { Path, Rect } from 'react-native-svg'
import { useCSSVariable } from 'uniwind'
import { useDevice } from '@vibeface/client/identity/context.tsx'
import { joinCopy, recoveryCopy } from '@vibeface/client/identity/copy.ts'
import type { Joining } from '@vibeface/client/identity/persistence.ts'
import { recoveryTarget } from '@vibeface/client/identity/recovery-link.ts'
import { ErrorText } from '@/components/action'
import { Panel, SafetyCode, Skeleton } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { useWorkspace } from '@/data/context'
import { Scanner } from '@/features/devices/scanner'
import { RecoveredStep, RecoveryRestore, RecoveryReview, RecoveryWaiting } from '@/features/recovery/recovery'
import { keepSwitchedLink, openedLink, switchedLink } from '@/lib/join-link'
import { move } from '@/lib/motion'
import { useRun } from '@/lib/use-run'
import { defaultName, self } from '@/platform'

const joinError = (cause: unknown) => humanError(cause instanceof Error ? cause.message : '', undefined, '这次加入')

export default function JoinScreen() {
  const workspace = useWorkspace()
  const device = useDevice()
  const session = workspace.session
  const url = useLinkingURL()
  const [lane, setLane] = useState<'invite' | 'recovery'>('invite')
  const { busy, error, run, cancel, clear } = useRun({ formatError: joinError })
  const submit = (invitation: string, name: string) => void run('join', ({ rebind }) => {
    submitted = invitation
    return workspace.actions.join(invitation, name, rebind)
  })
  const cancelJoin = () => { cancel(); workspace.actions.cancelJoin() }
  // A recovery link the camera opened goes straight to finding devices again, with its computer filled in.
  useEffect(() => { if (url && recoveryTarget(url)) setLane('recovery') }, [url])
  const recovering = Boolean(device.recovery || device.ready && device.recovered)
  // The request is out, so the Node has spent the link.
  useEffect(() => { if (session.phase === 'joining') spent = submitted }, [session.phase])
  const choosing = device.phase !== 'key_lost' && !device.review && !recovering && session.phase !== 'joining'
  // The safe-area view is not Uniwind-wrapped, so its size goes in `style`.
  return <SafeAreaView style={{ flex: 1 }}>
    <KeyboardAwareScrollView bottomOffset={24} contentContainerClassName="w-full max-w-md grow gap-6 self-center px-6 py-12" keyboardShouldPersistTaps="handled">
      {/* The name holds the open space; the actions sit low, where the thumb is. */}
      <View className="min-h-24 flex-1 justify-center">
        <Animated.View layout={move}><Wordmark /></Animated.View>
      </View>
      {device.phase === 'key_lost' ? <LostKey />
        : device.ready && device.recovered ? <RecoveredStep />
        : device.recovery ? <RecoveryWaiting />
        : device.review?.kind === 'recovery' ? <RecoveryReview />
        : session.phase === 'joining' ? <Waiting
          joinStatus={device.joining?.status ?? 'checking'}
          code={session.code}
          admin={session.admin}
          error={device.error || error}
          reconnecting={device.phase === 'reconnecting' || device.phase === 'disconnected'}
          onCancel={cancelJoin}
        />
        : lane === 'recovery' ? <Panel icon={ArchiveRestore} title={recoveryCopy.restoreTitle}><RecoveryRestore link={url} /></Panel>
        : <JoinForm busy={busy === 'join'} actionError={error} clearActionError={clear} onSubmit={submit} />}
      {choosing ? <View className="gap-1 border-t border-border pt-4">
        {lane === 'recovery'
          ? <Button variant="ghost" className="-ms-3 self-start" onPress={() => setLane('invite')}><Icon as={Link2} /><Text>{joinCopy.byLink}</Text></Button>
          : <>
            <NoComputer />
            <Button variant="ghost" className="-ms-3 self-start" onPress={() => setLane('recovery')}><Icon as={ArchiveRestore} /><Text>{recoveryCopy.restoreTitle}</Text></Button>
          </>}
      </View> : null}
    </KeyboardAwareScrollView>
  </SafeAreaView>
}

/** The app icon's "V" on its tile beside the name, as on the web's join page. */
function Wordmark() {
  const [background, foreground] = useCSSVariable(['--background', '--foreground']) as [string, string]
  return <View className="flex-row items-center gap-2">
    <Svg width={32} height={32} viewBox="0 0 64 64">
      <Rect width={64} height={64} rx={16} fill={foreground} />
      <Path d="M19 21l13 24 13-24" fill="none" stroke={background} strokeWidth={6.5} strokeLinecap="round" strokeLinejoin="round" />
    </Svg>
    <Text role="heading" className="text-xl font-medium tracking-tight">Vibeface</Text>
  </View>
}

/** A first phone with no computer yet: Vibeface runs on a computer first, and its 添加设备 brings the phone in. */
function NoComputer() {
  return <Pressable accessibilityRole="link" onPress={() => void openURL(joinCopy.installGuide).catch(() => {})}
    className="-mx-3 min-h-14 flex-row items-center gap-2 rounded-control px-4 py-2 active:bg-surface-muted">
    <Icon as={Laptop} />
    <View className="min-w-0 flex-1">
      <Text className="font-medium">{joinCopy.noComputer}</Text>
      <Text className="text-sm text-muted">{joinCopy.installFirst}</Text>
    </View>
    <Icon as={ExternalLink} className="size-4 text-muted" />
  </Pressable>
}

/** The phone's device key is gone; starting over makes a new one, then it joins again by link or recovery file. */
function LostKey() {
  const device = useDevice()
  const { busy, error, run } = useRun()
  return <Panel icon={ShieldAlert} title={joinCopy.rejoinTitle}>
    <Text className="text-muted">{self}保存的登录信息不见了。</Text>
    <ErrorText error={error} />
    <Button className="self-start" disabled={busy !== null} onPress={() => void run('restart', device.replaceLostKey)}><Text>{joinCopy.restart}</Text></Button>
  </Panel>
}

// A link is single-use: once a join request went out with it, coming back here after 取消 or 断开 must not offer it again.
let submitted = '', spent = ''

function JoinForm({ busy, actionError, clearActionError, onSubmit }: {
  busy: boolean; actionError: string; clearActionError(): void; onSubmit(invitation: string, name: string): void
}) {
  const device = useDevice()
  const url = useLinkingURL()
  const [switched] = useState(switchedLink)
  useEffect(() => { if (switched) keepSwitchedLink(null) }, [switched])
  const [invitation, setInvitation] = useState(switched ?? '')
  const [openingUrl] = useState(url)
  // An error belongs to the link it was about: a new one, typed, pasted, scanned or opened, starts clean.
  const [edited, setEdited] = useState(false)
  const edit = (text: string) => { setInvitation(text); setError(''); clearActionError(); setEdited(true) }
  // Every new `vibeface://join/<ticket>` refills the field, also the one a network switch erased the phone for.
  useEffect(() => {
    if (switched && url === openingUrl) return
    const link = openedLink(url)
    if (link && link !== spent) edit(link)
  }, [url])
  const [name, setName] = useState(defaultName)
  const [scanning, setScanning] = useState(false)
  const [error, setError] = useState('')
  const submitError = submitted === invitation.trim() ? actionError : ''
  useEffect(() => {
    if (spentInvite.test(submitError)) { setInvitation(''); setError(spentInviteText) }
  }, [submitError])
  // Checked as it changes, as on the web, down to a ticket that decodes: only a real join link counts as filled, so typing
  // or any other text keeps the field.
  const ready = device.linkTarget(invitation) !== null
  // A used or expired link says so as it opens, before the name and 加入; no answer leaves the form as it is.
  useEffect(() => {
    if (!ready) return
    let live = true
    const generation = device.connectionGeneration()
    void device.checkInvite(invitation.trim()).then((state) => {
      if (live && generation === device.connectionGeneration() && (state === 'used' || state === 'expired')) { setInvitation(''); setError(spentInviteText) }
    })
    return () => { live = false }
  }, [invitation, ready])
  if (scanning) return <Scanner title={joinCopy.scan} onCancel={() => setScanning(false)} onScanned={(link) => { edit(link); setScanning(false) }} />
  const invalid = !ready && invitation.trim() !== ''
  const saved = device.entries.at(-1)
  const savedName = saved ? device.entryName(saved) : ''
  const resume = saved ? <Button variant={ready ? 'secondary' : 'primary'} disabled={busy} onPress={() => device.resume()}>
    <Icon as={RotateCcw} /><Text>重新连接</Text>
  </Button> : null
  const failure = error || submitError || (edited ? '' : device.error)
  // Scanning leads; once there is a link it shrinks to one line, and the name and 加入 take over.
  if (ready) return <View className="gap-4">
    <View className="min-h-11 flex-row items-center gap-2 rounded-control bg-surface-muted/60 ps-3">
      <Icon as={Link2} className="text-muted" />
      <Text className="min-w-0 flex-1">{joinCopy.linkFilled}</Text>
      <Button variant="ghost" iconOnly accessibilityLabel="清除链接" onPress={() => edit('')}><Icon as={X} /></Button>
    </View>
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted">{joinCopy.deviceName}</Text>
      <Input accessibilityLabel={joinCopy.deviceName} value={name} onChangeText={setName} maxLength={64} />
    </View>
    <ErrorText error={failure} />
    <Button disabled={busy || !name.trim()} onPress={() => { setError(''); onSubmit(invitation.trim(), name.trim()) }}><Text>{busy ? joinCopy.joining : joinCopy.join}</Text></Button>
    {resume}
  </View>
  return <View className="gap-4">
    {resume ? <View className="gap-4 border-b border-border pb-6">
      <Text role="heading" className="text-lg font-medium">已断开原网络</Text>
      <Text className="text-sm text-muted">{savedName ? `上次连接的是“${savedName}”。` : ''}{self}仍保留原来的身份，可以直接回去，不用再加入。</Text>
      <ErrorText error={failure} />
      {resume}
    </View> : null}
    <Text role="heading" className="text-lg font-medium">{resume ? '用加入链接连接' : '连接你的网络'}</Text>
    <Text className="text-sm text-muted">{joinCopy.linkSource()}</Text>
    {resume ? null : <ErrorText error={failure} />}
    <Button variant={resume ? 'secondary' : 'primary'} onPress={() => setScanning(true)}><Icon as={Camera} /><Text>{joinCopy.scan}</Text></Button>
    <View className="gap-2">
      <Text className="text-sm font-medium text-muted">{joinCopy.byLink}</Text>
      <Textarea accessibilityLabel="加入链接" placeholder={joinCopy.paste} autoCapitalize="none" autoCorrect={false} numberOfLines={4}
        className="min-h-20 font-mono text-sm" value={invitation} onChangeText={edit} />
      {invalid ? <ErrorText error={joinCopy.notLink} /> : null}
      <Paste onText={edit} onError={setError} />
    </View>
  </View>
}

/** iOS's own paste control reads the clipboard without asking each time; elsewhere a button reads it. */
function Paste({ onText, onError }: { onText: (text: string) => void; onError: (message: string) => void }) {
  const [fill, ink] = useCSSVariable(['--surface-muted', '--foreground']) as [string, string]
  const paste = (value: string) => {
    const text = value.trim()
    if (text) onText(text)
    else onError('剪贴板里没有文字。请先复制加入链接。')
  }
  if (Clipboard.isPasteButtonAvailable) return <Clipboard.ClipboardPasteButton acceptedContentTypes={['plain-text', 'url']} backgroundColor={fill} foregroundColor={ink}
    cornerStyle="medium" style={{ alignSelf: 'flex-start', height: 44, width: 104 }} onPress={(data) => { if (data.type === 'text') paste(data.text) }} />
  return <Button variant="ghost" className="-ms-3 self-start" onPress={() => void Clipboard.getStringAsync().then(paste, () => onError('没能读取剪贴板。可以长按输入框粘贴，或扫码加入。'))}>
    <Icon as={ClipboardPaste} /><Text>粘贴</Text>
  </Button>
}

function Waiting({ joinStatus, code, admin, error, reconnecting, onCancel }: {
  joinStatus: Joining['status']
  code: string | null
  admin?: string
  error: string
  reconnecting: boolean
  onCancel: () => void
}) {
  const awaitingAcceptance = joinStatus === 'pending'
  const checking = joinStatus === 'checking'
  const title = awaitingAcceptance ? joinCopy.acceptOnComputer : checking ? joinCopy.joining : joinCopy.waiting
  const status = awaitingAcceptance
    ? joinCopy.acceptOnComputerHint
    : code ? joinCopy.compareCode(admin) : checking ? joinCopy.checkingDelivery : joinCopy.showCode
  return <Panel icon={Hourglass} title={title}>
    <Text role="status" accessibilityLiveRegion="polite" className="text-muted">{status}</Text>
    {code ? <SafetyCode code={code} /> : joinStatus === 'confirming' ? <Skeleton className="h-8 w-40" /> : null}
    {reconnecting ? <Text className="text-sm text-muted">{joinCopy.reconnecting}</Text> : null}
    <ErrorText error={error} />
    {reconnecting ? <Text className="text-sm text-muted">{joinCopy.offlineExit}</Text> : null}
    <Button variant="ghost" className="-ms-3 self-start" onPress={onCancel}><Text>{joinCopy.stopWaiting}</Text></Button>
  </Panel>
}
