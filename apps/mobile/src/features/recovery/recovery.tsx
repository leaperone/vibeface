import * as Clipboard from 'expo-clipboard'
import * as DocumentPicker from 'expo-document-picker'
import * as Haptics from 'expo-haptics'
import { ArchiveRestore, BellRing, CalendarClock, ChevronRight, CircleCheck, CircleMinus, CirclePlus, ClipboardPaste, Download, FileCheck, FileKey, FileWarning, Hand, Hourglass, KeyRound, Laptop, LifeBuoy, QrCode, Shield, ShieldAlert, ShieldCheck, ShieldX, Smartphone, X, type LucideIcon } from 'lucide-react-native'
import { useEffect, useRef, useState } from 'react'
import { Alert, Pressable, View } from 'react-native'
import { Link, useRouter } from 'expo-router'
import { useDevice, useRecoveryCode } from '@vibeface/client/identity/context.tsx'
import { passwordCopy, recoveryChanges, recoveryCopy, whenText } from '@vibeface/client/identity/copy.ts'
import { entryAddress, messageOf, type ConnectionEntry, type PendingRecovery } from '@vibeface/client/lib/node.ts'
import { recoveryTarget } from '@vibeface/client/identity/recovery-link.ts'
import { passphrase, passwordStrength, recoveryFileStem } from '@vibeface/client/lib/secure.ts'
import { ErrorText } from '@/components/action'
import { ActionCard, Panel, toast } from '@/components/kit'
import { Button } from '@/components/arc/button'
import { Icon } from '@/components/arc/icon'
import { Input } from '@/components/arc/input'
import { Switch } from '@/components/arc/switch'
import { Text } from '@/components/arc/text'
import { Textarea } from '@/components/arc/textarea'
import { deviceIcon } from '@/features/devices/device-icon'
import { Scanner } from '@/features/devices/scanner'
import { useWide } from '@/lib/layout'
import { useRun } from '@/lib/use-run'
import { defaultName, self } from '@/platform'
import { privateFiles, type OwnedPickedFile } from '@/platform/files'
import { useSelectionOwner } from '@/lib/use-selection-owner'

type PickedFile = { name: string; file: OwnedPickedFile }

type Selection = ReturnType<typeof useSelectionOwner<OwnedPickedFile>>
const dropped = () => new Error('选择文件期间页面或所连的设备已变化，这个文件没有用上。请重新选择。')

/**
 * Picks the recovery file from Files; the picked copy reads as the `RecoveryFile` the shared provider opens.
 * The system picker can put the app in the background and drop its connection, so the choice belongs to the
 * selection owner, which outlives a reconnect and ends with its page or network.
 */
function FilePick({ picked, selection, onPick, disabled }: { picked: PickedFile | null; selection: Selection; onPick(file: PickedFile): void; disabled?: boolean }) {
  const latest = useRef({ picked, onPick, disabled, generation: 0, mounted: true })
  if (latest.current.picked !== picked || latest.current.disabled !== disabled) latest.current.generation++
  latest.current = { ...latest.current, picked, onPick, disabled }
  const picking = useRef(false)
  useEffect(() => {
    latest.current.mounted = true
    return () => { latest.current.mounted = false; latest.current.generation++ }
  }, [])
  const choose = async () => {
    if (picking.current || !latest.current.mounted || latest.current.disabled) return
    picking.current = true
    const owner = selection.current, previous = latest.current.picked, request = ++latest.current.generation
    const check = (active: () => boolean) => {
      if (!active() || !owner || selection.current !== owner || !latest.current.mounted || latest.current.disabled || latest.current.picked !== previous || latest.current.generation !== request) throw dropped()
      return owner
    }
    try { await privateFiles.run(async (active) => {
      const result = await DocumentPicker.getDocumentAsync({ type: ['application/json', 'public.json', '*/*'], copyToCacheDirectory: true })
      const asset = result.assets?.[0]
      if (result.canceled) return
      if (!asset) throw new Error('系统没有返回所选文件。请重新选择。')
      let candidate: OwnedPickedFile | undefined, handedOff = false
      let retained: Awaited<ReturnType<typeof privateFiles.retain>> | undefined
      const errors: unknown[] = []
      try {
        check(active)
        retained = await privateFiles.retain(asset.uri)
        const held = check(active)
        candidate = privateFiles.ownedFile(retained)
        handedOff = held.replace([candidate])
        if (!handedOff) throw dropped()
        latest.current.onPick({ name: asset.name, file: candidate })
      } catch (cause) { errors.push(cause) }
      finally {
        if (retained && !handedOff) {
          try { if (candidate) await candidate.dispose(); else privateFiles.release(retained.uri) } catch (cause) { errors.push(cause) }
        }
        try { privateFiles.releasePicker(asset.uri) } catch (cause) { errors.push(cause) }
        if (errors.length) throw errors.length === 1 ? errors[0] : new AggregateError(errors, '未能读取恢复文件或清理选择副本。')
      }
    }) } catch (cause) { Alert.alert('未能读取恢复文件', messageOf(cause)) }
    finally { picking.current = false }
  }
  return <Button variant="secondary" className="self-start" disabled={disabled} onPress={() => void choose()}>
    <Icon as={picked ? FileCheck : FileKey} className={picked ? 'text-success' : undefined} />
    <Text numberOfLines={1} className="shrink">{picked ? picked.name : '选择恢复文件'}</Text>
  </Button>
}

const passwordProps = { secureTextEntry: true, autoCapitalize: 'none', autoCorrect: false } as const
const hint = (icon: LucideIcon, text: string, tone = 'text-muted') => <View className="flex-row items-center gap-2"><Icon as={icon} className={`size-4 ${tone}`} /><Text className={`min-w-0 flex-1 text-sm ${tone}`}>{text}</Text></View>

/** Find devices again with the recovery file and its password, through a Node the file lists or one named by a QR code or link. */
export function RecoveryRestore({ link }: { link?: string | null }) {
  const device = useDevice()
  const { busy, error, run, clear } = useRun()
  const [target, setTarget] = useState<ConnectionEntry | null>(() => (link && recoveryTarget(link)) || null)
  const [choosing, setChoosing] = useState(false)
  // Another Node or file takes the last try's error away.
  const aim = (entry: ConnectionEntry | null) => { setTarget(entry); setChoosing(false); clear() }
  // Every recovery link the camera opens again fills in its computer.
  useEffect(() => { const found = link ? recoveryTarget(link) : null; if (found) aim(found) }, [link])
  const [picked, setPicked] = useState<PickedFile | null>(null)
  const pickedRef = useRef(picked)
  const [cleanupError, setCleanupError] = useState('')
  const selection = useSelectionOwner<OwnedPickedFile>('recovery-input', () => { pickedRef.current = null; setPicked(null) }, (cause) => setCleanupError(messageOf(cause)))
  const pickFile = (next: PickedFile) => {
    pickedRef.current = next
    setPicked(next)
    clear()
  }
  const [password, setPassword] = useState('')
  const [name, setName] = useState(defaultName)
  const submit = () => void run('restore', async ({ current, rebind }) => {
    const submitted = pickedRef.current, owner = selection.current
    if (!submitted || !owner) throw new Error(recoveryCopy.pickFile)
    const typed = password
    // A failed try keeps the chosen file and name; only the typed password leaves the screen.
    setPassword('')
    await owner.use(async ([file]) => {
      await device.beginRecovery({ file, password: typed, name: name.trim(), entry: target }, rebind)
      if (current() && selection.current === owner && pickedRef.current === submitted && owner.replace([])) { pickedRef.current = null; setPicked(null) }
    })
  })
  const locked = busy !== null || Boolean(device.review)
  return <View className="gap-4">
    <Text className="text-sm text-muted">{recoveryCopy.scope}</Text>
    <FilePick picked={picked} selection={selection} onPick={pickFile} disabled={locked} />
    <Input {...passwordProps} accessibilityLabel="恢复密码" placeholder="恢复密码" value={password} onChangeText={setPassword} editable={!locked} />
    <Input accessibilityLabel={`${self}叫什么？`} placeholder={`${self}叫什么？`} value={name} onChangeText={setName} maxLength={128} editable={!locked} />
    {choosing ? <PickTarget onPicked={aim} /> : <View className="min-h-11 flex-row items-center gap-2 rounded-control bg-surface-muted/60 ps-3">
      <Icon as={Laptop} className="size-4 text-muted" />
      <View className="min-w-0 flex-1 py-1.5">
        <Text className="text-sm text-muted">{recoveryCopy.target}</Text>
        <Text numberOfLines={1} ellipsizeMode="middle">{target ? entryAddress(target) : recoveryCopy.autoTarget}</Text>
      </View>
      {target ? <Button variant="ghost" iconOnly accessibilityLabel={recoveryCopy.useAutoTarget} disabled={locked} onPress={() => aim(null)}><Icon as={X} /></Button>
        : <Button variant="ghost" disabled={locked} onPress={() => { setChoosing(true); clear() }}><Text>{recoveryCopy.pickTarget}</Text></Button>}
    </View>}
    <ErrorText error={error || cleanupError} />
    <Button disabled={locked || choosing || !picked || !password || !name.trim()} onPress={submit}>
      <Text>{busy ? '打开中' : '下一步'}</Text>
    </Button>
  </View>
}

/** Which computer to recover through: scanned from the QR code its web page shows under 在手机上完成找回, or pasted as that link. */
function PickTarget({ onPicked }: { onPicked(entry: ConnectionEntry | null): void }) {
  const [scanning, setScanning] = useState(false)
  const [text, setText] = useState('')
  const [wrong, setWrong] = useState(false)
  const take = (value: string) => {
    const found = recoveryTarget(value)
    setText(value); setWrong(!found && value.trim() !== '')
    if (found) onPicked(found)
  }
  if (scanning) return <Scanner title={recoveryCopy.scan} onCancel={() => setScanning(false)} onScanned={(value) => { setScanning(false); take(value) }} />
  return <View className="gap-4">
    <Text className="text-sm text-muted">{recoveryCopy.scanWhere}</Text>
    <Button onPress={() => setScanning(true)}><Icon as={QrCode} /><Text>{recoveryCopy.scan}</Text></Button>
    <View className="gap-2">
      <Textarea accessibilityLabel={recoveryCopy.pasteLabel} placeholder={recoveryCopy.paste} autoCapitalize="none" autoCorrect={false} numberOfLines={3}
        className="min-h-16 font-mono text-sm" value={text} submitBehavior="blurAndSubmit" returnKeyType="done"
        // A half-typed link can already parse to another port, so typed text is read once it is finished.
        onChangeText={value => { setText(value); setWrong(false) }} onEndEditing={event => take(event.nativeEvent.text)} />
      <Button variant="ghost" className="-ms-3 self-start" onPress={async () => take((await Clipboard.getStringAsync().catch(() => '')).trim())}>
        <Icon as={ClipboardPaste} /><Text>粘贴</Text>
      </Button>
    </View>
    {wrong ? <ErrorText error={recoveryCopy.notRecoveryLink} /> : null}
    <Button variant="ghost" className="-ms-3 self-start" onPress={() => onPicked(null)}><Text>{recoveryCopy.useAutoTarget}</Text></Button>
  </View>
}

/** After unlocking a recovery file: keep every device except the lost ones. */
export function RecoveryReview() {
  const device = useDevice()
  const review = device.review
  const { busy, error, run, cancel } = useRun()
  const [lost, setLost] = useState<string[]>([])
  if (review?.kind !== 'recovery') return null
  // As on the web: the kept devices go as the file listed them, with no choice of who manages.
  const recover = () => void run('recover', ({ rebind }) => device.confirmRecovery(review.members.filter((member) => member.device_id === review.requiredNode || !lost.includes(member.device_id)), rebind))
  return <Panel icon={ArchiveRestore} title={recoveryCopy.whichLost}>
    <View className="gap-2">
      {[...review.members].sort((a, b) => Number(b.device_id === review.requiredNode) - Number(a.device_id === review.requiredNode)).map((member) => {
        const required = member.device_id === review.requiredNode
        const gone = lost.includes(member.device_id)
        return <View key={member.device_id} className="min-h-12 flex-row items-center gap-2 rounded-control bg-surface-muted/60 px-3">
          <Icon as={deviceIcon({ kind: member.kind, name: member.name, current: false })} className="size-4 text-muted" />
          <View className="min-w-0 flex-1 py-1.5">
            <Text numberOfLines={1} className={gone ? 'text-muted line-through' : undefined}>{member.name}</Text>
            {gone ? <Text className="text-sm text-danger">{recoveryCopy.removeAfterEffective}</Text> : null}
          </View>
          {required ? <Text className="text-sm text-muted">当前连接</Text> : <>
            <Text className="text-sm">丢了</Text>
            <Switch accessibilityLabel={`${member.name} 丢了`} value={gone} disabled={busy !== null} onValueChange={(on) => setLost(on ? [...lost, member.device_id] : lost.filter((id) => id !== member.device_id))} />
          </>}
        </View>
      })}
    </View>
    {hint(Hourglass, recoveryCopy.delay)}
    {hint(FileKey, '会保存新的恢复文件，生效后旧文件作废')}
    <ErrorText error={error} />
    <View className="flex-row justify-between gap-2">
      <Button variant="ghost" className="-ms-3" onPress={() => { cancel(); device.cancelSensitive() }}><Text>取消</Text></Button>
      <Button disabled={busy !== null} onPress={recover}><Text>{busy ? '找回中' : '找回'}</Text></Button>
    </View>
    {busy ? <Text className="text-sm text-muted">{recoveryCopy.cancelLate}</Text> : null}
  </Panel>
}

/** Shared by waiting and recovered: the new file, saved through the share sheet, then the promise it is kept apart from its password. */
function SaveRecoveryFile({ code, saved, onSaved, save }: { code: string; saved: boolean; onSaved(saved: boolean): void; save?: { done: boolean; run(): void } }) {
  const done = saved || save?.done === true
  return <>
    {hint(LifeBuoy, recoveryCopy.why)}
    {save ? hint(FileWarning, recoveryCopy.onlyCopy) : null}
    {done ? <View className="min-h-11 flex-row items-center gap-2 rounded-control bg-surface-muted/60 ps-3">
      <Icon as={CircleCheck} className="size-4 text-success" />
      {/* The code is what tells files apart; on a narrow screen the shared prefix gives way first. */}
      <Text accessibilityLabel={`已打开分享 ${recoveryFileStem(code)}`} numberOfLines={1} ellipsizeMode="head" className="min-w-0 flex-1 py-2 font-mono text-sm">
        <Text className="font-mono text-sm text-muted">{recoveryFileStem('')}</Text><Text className="font-mono text-sm font-medium tracking-wide">{code}</Text>
      </Text>
      {save ? <Button variant="ghost" onPress={save.run}><Text>重新分享</Text></Button> : null}
    </View> : save ? <Button className="self-start" onPress={save.run}><Icon as={Download} /><Text>另存恢复文件</Text></Button> : <Text className="text-sm text-muted">{recoveryCopy.noCopy}</Text>}
    {save ? <Text className="text-sm text-muted">应用内保留密封副本。关闭分享不会自动另存，请确认已保存到应用外。</Text> : null}
    <View className="min-h-11 flex-row items-center justify-between gap-3">
      <Text className={`min-w-0 flex-1 ${done || !save ? '' : 'text-muted'}`}>{recoveryCopy.keptApart}</Text>
      {/* With no copy left, the person's word is the way on. */}
      <Switch accessibilityLabel={recoveryCopy.keptApart} value={saved} disabled={!done && !!save} onValueChange={onSaved} />
    </View>
  </>
}

/** Hands the kept file to the share sheet again; a failure stays next to the button. */
function useSaveAgain() {
  const { unsavedRecovery: file, downloadUnsavedRecovery } = useDevice()
  const [error, setError] = useState('')
  const save = file ? { done: file.attempted, run: () => { setError(''); downloadUnsavedRecovery().catch((cause) => setError(messageOf(cause))) } } : undefined
  return { save, error }
}

/** A new file this phone made and still holds, offered again until it is confirmed kept apart from its password. */
function UnsavedRecoveryFile({ rotated = false }: { rotated?: boolean }) {
  const { unsavedRecovery, forgetUnsavedRecovery } = useDevice()
  const { save, error } = useSaveAgain()
  const [clearError, setClearError] = useState('')
  if (!unsavedRecovery || !save) return null
  return <View className="gap-3 border-t border-border pt-4">
    <View className="flex-row items-center gap-2"><Icon as={FileKey} className="size-4 text-muted" /><Text role="heading" className="font-medium">{recoveryCopy.saveNew}</Text></View>
    {rotated ? null : hint(KeyRound, recoveryCopy.samePassword)}
    <SaveRecoveryFile code={unsavedRecovery.code} saved={false} onSaved={(saved) => { if (saved) { try { forgetUnsavedRecovery() } catch (cause) { setClearError(messageOf(cause)) } } }} save={save} />
    <ErrorText error={error || clearError} />
  </View>
}

/** Someone is recovering the network with a recovery file; this managing phone can stop it before it takes effect. */
/** `reopened`: a recovery whose reminder was put away, opened again from settings. */
export function RecoveryPendingCard({ reopened }: { reopened?: PendingRecovery }) {
  const device = useDevice()
  const { busy, error, run } = useRun()
  const pending = device.pendingRecovery ?? reopened
  if (!pending) return null
  const changes = recoveryChanges(pending, device.directory?.members ?? [])
  const confirm = () => Alert.alert(recoveryCopy.confirmAsk, recoveryCopy.confirmNote, [
    { text: '取消', style: 'cancel' },
    { text: recoveryCopy.confirm, onPress: () => void run('confirm', async ({ current }) => { await device.approveRecovery(pending.checkpoint); if (current()) toast(recoveryCopy.confirmDone, 'success') }) },
  ])
  const stop = () => Alert.alert(recoveryCopy.stopAsk, recoveryCopy.stopNote, [
    { text: '取消', style: 'cancel' },
    { text: recoveryCopy.stop, style: 'destructive', onPress: () => void run('stop', async ({ current }) => { await device.vetoRecovery(pending.checkpoint); if (current()) { toast(recoveryCopy.stopDone, 'success'); void Haptics.notificationAsync(Haptics.NotificationFeedbackType.Success) } }) },
  ])
  // Stopping is the safe answer, so it leads at full weight; letting it take effect early comes last and quietest.
  return <ActionCard icon={ShieldAlert} tone="danger" title={recoveryCopy.pending} actions={<View className="w-full gap-2">
    <Button variant="danger" disabled={busy !== null} onPress={stop}>
      <Icon as={Hand} /><Text>{busy ? '处理中' : recoveryCopy.stop}</Text>
    </Button>
    {device.pendingRecovery ? <Button variant="secondary" disabled={busy !== null} onPress={() => { device.dismissPendingRecovery(); toast(recoveryCopy.itsMeDone(pending.effective_at_ms - device.nodeClockOffset)) }}><Text>{recoveryCopy.itsMe}</Text></Button> : null}
    <Button variant="ghost" disabled={busy !== null} onPress={confirm}><Icon as={ShieldCheck} /><Text>{recoveryCopy.confirm}</Text></Button>
  </View>}>
    {hint(Hourglass, recoveryCopy.effectiveIn(pending.effective_at_ms - device.nodeClockOffset), 'text-danger')}
    {changes.some(({ added }) => !added) ? <Text className="text-sm text-muted">{recoveryCopy.outIfNotStopped}</Text> : null}
    {changes.map(({ member, added }) => {
      const current = member.device_id === device.identity?.deviceId
      return <View key={member.device_id} className="min-w-0 flex-row items-center gap-2">
        <Icon as={added ? CirclePlus : CircleMinus} accessibilityLabel={added ? '加入' : '移出'} className={`size-4 ${added ? 'text-warning' : 'text-danger'}`} />
        <Icon as={deviceIcon({ kind: member.kind, name: member.name, current })} className="size-4 text-muted" />
        <Text numberOfLines={1} className={`shrink ${added ? '' : 'text-muted line-through'}`}>{member.name}</Text>
        {added ? <Text className="rounded-control bg-warning-subtle px-1.5 text-sm text-warning">{recoveryCopy.added}</Text>
          : current ? <Text className="rounded-control bg-surface-muted px-1.5 text-sm text-muted">{self}</Text> : null}
      </View>
    })}
    <ErrorText error={error} />
  </ActionCard>
}

/** Compact inline alert banner on home while a recovery waits; one tap leads to 设置 to stop or confirm it. */
export function RecoveryBanner({ className }: { className?: string }) {
  const device = useDevice()
  const router = useRouter()
  const wide = useWide()
  const pending = device.pendingRecovery
  if (!pending) return null
  const openSettings = () => {
    if (wide) {
      router.replace('/settings')
      return
    }
    if (router.canDismiss()) router.dismissAll()
    router.replace({ pathname: '/settings', params: { tab: '1' } })
  }
  return <Pressable accessibilityRole="link" onPress={openSettings} className={`min-h-11 flex-row items-center gap-2.5 rounded-panel border border-danger-border bg-surface py-1.5 ps-3 pe-2 active:bg-surface-muted ${className ?? ''}`}>
    <Icon as={ShieldAlert} className="size-5 text-danger" />
    <Text numberOfLines={1} className="min-w-0 flex-1 font-medium">{recoveryCopy.pending}</Text>
    <Text className="text-sm text-danger" style={{ fontVariant: ['tabular-nums'] }}>{recoveryCopy.effectiveIn(pending.effective_at_ms - device.nodeClockOffset)}</Text>
    <Icon as={ChevronRight} className="size-4 text-muted" />
  </Pressable>
}

/** Above the chat while a recovery waits: a managing phone sees it without going to 设置, and one tap leads there. */
export function RecoveryAlert({ top }: { top: number }) {
  const device = useDevice()
  if (!device.pendingRecovery) return null
  return <View pointerEvents="box-none" className="absolute inset-x-0 w-full max-w-3xl self-center px-4" style={{ top: top + 8 }}>
    <RecoveryBanner />
  </View>
}

/** Left after stopping a recovery: whoever started it holds the file, so a new password retires it. */
export function RotateHintCard() {
  const device = useDevice()
  if (!device.rotateHint) return null
  return <ActionCard icon={ShieldAlert} title={recoveryCopy.leaked} actions={<>
    <Button variant="ghost" onPress={device.dismissRotateHint}><Text>{recoveryCopy.later}</Text></Button>
    <Link href="/recovery" asChild><Button><Text>{recoveryCopy.rotate}</Text></Button></Link>
  </>}>
    {hint(Hand, recoveryCopy.leakedNote)}
  </ActionCard>
}

/** This phone's recovery while it waits on the device it went through, or once one of the devices it would replace stopped it. */
export function RecoveryWaiting() {
  const { recovery, pauseRecovery, dismissRecovery, forgetUnsavedRecovery } = useDevice()
  if (recovery?.status === 'stopped') return <Panel icon={ShieldX} title={recoveryCopy.stopped}>
    <Text className="text-muted">{recoveryCopy.stoppedNote}</Text>
    <Button className="self-end" onPress={() => { forgetUnsavedRecovery(); dismissRecovery() }}><Text>知道了</Text></Button>
  </Panel>
  const at = recovery?.status === 'waiting' ? recovery.effectiveAt : null
  return <Panel icon={Hourglass} title={recoveryCopy.waiting}>
    {at === null ? null : <>
      <Text role="status" className="text-lg font-medium" style={{ fontVariant: ['tabular-nums'] }}>{recoveryCopy.left(at)}</Text>
      {hint(CalendarClock, `${whenText(at)} ${recoveryCopy.autoEnter}`)}
    </>}
    {hint(BellRing, recoveryCopy.managersSee)}
    {hint(Smartphone, recoveryCopy.closeAppOk)}
    {/* Saving the new file is a separate thing to do now, not part of the wait. */}
    <UnsavedRecoveryFile />
    {at === null ? <Button variant="ghost" className="self-start" onPress={pauseRecovery}><Text>返回</Text></Button> : null}
  </Panel>
}

/** After a recovery took effect, before anything else: its new file gets confirmed as kept apart from its password. */
export function RecoveredStep() {
  const { directory, finishRecovered, forgetUnsavedRecovery, savedRecovery, rotation, unsavedRecovery: file } = useDevice()
  const code = useRecoveryCode(directory?.recovery_key)
  const { save, error } = useSaveAgain()
  const [chosen, setSaved] = useState<boolean | null>(null)
  const unsettled = !file && rotation.pending
  // Confirmed while the recovery waited counts here too.
  const saved = !file && !unsettled && (chosen ?? savedRecovery !== null)
  const [clearError, setClearError] = useState('')
  return <Panel icon={FileKey} title={recoveryCopy.saveNew}>
    {hint(CircleCheck, recoveryCopy.recovered, 'text-success')}
    {unsettled ? null : <SaveRecoveryFile code={file?.code ?? savedRecovery ?? code ?? ''} saved={saved} onSaved={(value) => { try { if (value) forgetUnsavedRecovery(); setSaved(value) } catch (cause) { setClearError(messageOf(cause)) } }} save={save} />}
    {!file && !saved ? <ReplaceRecovery /> : null}
    <ErrorText error={error || clearError} />
    <Button className="self-end" disabled={!saved} onPress={finishRecovered}><Text>完成</Text></Button>
  </Panel>
}

/** Under a new recovery password, as on the web: an icon and a word for how hard it is to guess, and why a weak one is refused. */
function PasswordStrength({ password, tried }: { password: string; tried: boolean }) {
  const strength = password ? passwordStrength(password) : null
  if (!strength || strength.level === 'weak' && strength.problem === 'short' && !tried) return <Text className={tried ? 'text-sm text-danger' : 'text-sm text-muted'}>{passwordCopy.short}</Text>
  const tone = strength.level === 'weak' ? 'text-danger' : strength.level === 'strong' ? 'text-success' : 'text-muted'
  return <View className="flex-row items-center gap-1.5">
    <Icon as={strength.level === 'weak' ? ShieldX : strength.level === 'strong' ? ShieldCheck : Shield} className={`size-4 ${tone}`} />
    <Text className={`shrink text-sm ${tone}`}>{passwordCopy.label[strength.level]}{strength.level === 'weak' ? ` · ${passwordCopy[strength.problem]}` : ''}</Text>
  </View>
}

/** A new recovery file under a new password; every older file stops working. The file is offered once the change is in effect. */
export function ReplaceRecovery() {
  const device = useDevice()
  const { rotation } = device
  // Progress and outcome belong to this change, so they outlive a reconnect.
  const [working, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [picked, setPicked] = useState<PickedFile | null>(null)
  const pickedRef = useRef(picked)
  const [cleanupError, setCleanupError] = useState('')
  const selection = useSelectionOwner<OwnedPickedFile>(device.ready?.principal.network_id, () => { pickedRef.current = null; setPicked(null) }, (cause) => setCleanupError(messageOf(cause)))
  const pickFile = (next: PickedFile) => {
    pickedRef.current = next
    setPicked(next)
  }
  const [oldPassword, setOldPassword] = useState('')
  const [password, setPassword] = useState('')
  const [tried, setTried] = useState(false)
  // A failed try keeps what was typed; a change to any field takes the old error away.
  const change = <T,>(set: (value: T) => void) => (value: T) => { set(value); setError(''); device.clearRotationError() }
  const act = async (work: () => Promise<void>) => {
    if (working) return
    setBusy(true); setError('')
    try { await work() } catch (cause) { setError(messageOf(cause, '换密码')) } finally { setBusy(false) }
  }
  const submit = () => void act(async () => {
    const submitted = pickedRef.current, owner = selection.current
    if (!submitted || !owner) throw new Error(recoveryCopy.pickFile)
    setTried(true)
    await owner.use(async ([file]) => {
      await device.replaceRecoveryFile({ file, oldPassword, password: passphrase(password) })
      if (selection.current === owner && pickedRef.current === submitted && owner.replace([])) {
        pickedRef.current = null; setPicked(null)
        setOldPassword(''); setPassword(''); setTried(false)
      }
    })
  })
  // A change settled later, by 继续换密码 or a reconnect, also spends what was typed.
  const wasDone = useRef(rotation.done)
  useEffect(() => {
    if (working) return
    const settled = rotation.done && !wasDone.current
    wasDone.current = rotation.done
    if (!settled) return
    if (pickedRef.current && selection.current?.replace([])) { pickedRef.current = null; setPicked(null) }
    setOldPassword(''); setPassword(''); setTried(false); setError('')
  }, [rotation.done, working])
  const busy = working || rotation.busy
  const locked = busy || Boolean(device.review)
  const shown = rotation.error || error || cleanupError
  if (rotation.pending && !busy) return <View className="gap-4">
    <Text role="heading" className="font-medium">{recoveryCopy.rotatePending}</Text>
    <ErrorText error={shown} />
    <Button onPress={() => void act(device.resumeRotation)}><Text>{recoveryCopy.rotateResume}</Text></Button>
  </View>
  return <View className="gap-4">
    <Text className="text-sm text-muted">{recoveryCopy.replaceHint}</Text>
    <FilePick picked={picked} selection={selection} onPick={change(pickFile)} disabled={locked} />
    <View className="gap-1.5">
      <Text className="text-sm font-medium">{recoveryCopy.oldPassword}</Text>
      <Input {...passwordProps} accessibilityLabel={recoveryCopy.oldPassword} value={oldPassword} onChangeText={change(setOldPassword)} editable={!locked} />
    </View>
    <View className="gap-1.5">
      <Text className="text-sm font-medium">{recoveryCopy.newPassword}</Text>
      <Input {...passwordProps} accessibilityLabel={recoveryCopy.newPassword} value={password} onChangeText={change(setPassword)} editable={!locked} />
      <PasswordStrength password={password} tried={tried} />
    </View>
    {rotation.done ? <Text role="status" className="text-sm text-success">{recoveryCopy.replaced}</Text> : null}
    <ErrorText error={shown} />
    <Button disabled={locked || !picked || !oldPassword || !password} onPress={submit}>
      <Text>{busy ? '处理中' : '换密码并保存新文件'}</Text>
    </Button>
    {device.recovered ? null : <UnsavedRecoveryFile rotated />}
  </View>
}
