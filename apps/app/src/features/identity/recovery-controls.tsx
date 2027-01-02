import { ActionCard,BusyIcon,claimFocus,Details,FilePicker,InlineError,Panel,PasswordInput,SettingsDisclosure,SettingsRow,toast,WaitingDot } from '@/components/arc/product-kit'
import { deviceIcon } from '@/features/devices/device-icon'
import { defaultBrowserName } from '@/lib/device-name'
import { useClipboard } from '@/lib/use-clipboard'
import { cn } from '@/lib/utils'
import { encodeQrCode } from '@/lib/qr-code'
import { Link } from '@tanstack/react-router'
import { useDevice,useRecoveryCode } from '@vibeface/client/identity/context.tsx'
import { passwordCopy,recoveryChanges,recoveryCopy,securityCopy,whenText } from '@vibeface/client/identity/copy.ts'
import { recoveryEntry,recoveryLink } from '@vibeface/client/identity/recovery-link.ts'
import { entryAddress,messageOf,parseEntry,type PendingRecovery } from '@vibeface/client/lib/node.ts'
import { passphrase,passwordStrength,recoveryFileStem } from '@vibeface/client/lib/secure.ts'
import { useGenerationAction } from '@vibeface/client/lib/use-generation-action.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Checkbox } from "@vibeface/uiarc/checkbox/checkbox.tsx"
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Switch } from "@vibeface/uiarc/switch/switch.tsx"
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { ArchiveRestore,BellRing,CalendarClock,ChevronRight,CircleCheck,CircleMinus,CirclePlus,Copy,Download,FileKey,FileWarning,Hand,Hourglass,KeyRound,Laptop,LifeBuoy,ScanLine,Shield,ShieldAlert,ShieldCheck,ShieldX,Smartphone,type LucideIcon } from 'lucide-react'
import { useEffect,useMemo,useRef,useState,type ReactNode } from 'react'

const PASSWORD_FORM = 'recovery-password'

function field(form: HTMLFormElement, name: string) { const element = form.elements.namedItem(name); return element instanceof HTMLInputElement || element instanceof HTMLTextAreaElement ? element.value : '' }
/** A failed try keeps the chosen file and name; only typed passwords leave the page. */
function clearPasswords(form: HTMLFormElement) { for (const input of form.querySelectorAll<HTMLInputElement>('input[name$=password]')) input.value = '' }
function fileOf(form: HTMLFormElement) { const element = form.elements.namedItem('bundle'); const file = element instanceof HTMLInputElement ? element.files?.[0] : null; if (!file) throw new Error(recoveryCopy.pickFile); return file }

/** The file that still works: the code its name carries; the day it was set shows under 安全. */
export function CurrentRecoveryFile() {
  const { directory } = useDevice()
  const code = useRecoveryCode(directory?.recovery_key)
  if (!code) return null
  return <SettingsRow icon={FileKey} label={recoveryCopy.file} description={<span title={recoveryFileStem(code)}>{recoveryCopy.codeLabel} <span className="font-medium tracking-wide text-foreground">{code}</span></span>} />
}

/**
 * Under a new recovery password: an icon and a word for how hard it is to guess, and why a weak one is refused.
 * `tried`: a submit was refused, so a too-short one turns red too.
 */
export function PasswordStrength({ id, password, tried = false }: { id: string; password: string; tried?: boolean }) {
  const strength = password ? passwordStrength(password) : null
  if (!strength || strength.level === 'weak' && strength.problem === 'short' && !tried) return <span id={id} className={cn('text-sm font-normal', tried ? 'text-danger' : 'text-secondary')}>{passwordCopy.short}</span>
  const Icon = strength.level === 'weak' ? ShieldX : strength.level === 'strong' ? ShieldCheck : Shield
  return <span id={id} className={cn('flex items-center gap-1.5 text-sm font-normal', strength.level === 'weak' ? 'text-danger' : strength.level === 'strong' ? 'text-success' : 'text-secondary')}>
    <Icon aria-hidden="true" className="size-4 shrink-0" />{passwordCopy.label[strength.level]}{strength.level === 'weak' ? <span className="min-w-0">· {passwordCopy[strength.problem]}</span> : null}
  </span>
}

/** What a phone scans in its 用恢复文件找回 to know which computer to go through; it holds no key and lets no one in. */
export function PhoneRecovery() {
  const device = useDevice()
  const entry = recoveryEntry(device.entrances, device.ready?.entry ?? null)
  const link = entry ? recoveryLink(entry) : null
  const qr = useMemo(() => encodeQrCode(link ?? ''), [link])
  const { copied, copy } = useClipboard(link)
  if (!link) return null
  return <SettingsDisclosure icon={Smartphone} label={recoveryCopy.byPhone}>
      {qr.kind === 'encoded' ? <>
        <img src={qr.image} alt={recoveryCopy.qr} className="size-48 rounded-control bg-white p-2" />
        <p className="flex items-center gap-2 text-sm text-secondary"><ScanLine aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.scanHint}</p>
      </> : <>
        <InlineError error="无法生成二维码，请复制链接。" />
        <Textarea label="链接原文" readOnly className="font-mono" value={link} onFocus={(event) => event.target.select()} />
      </>}
      <Button type="button" variant="secondary" size="sm" className="w-fit" onClick={() => { void copy(link) }}>
        {copied ? <CircleCheck aria-hidden="true" className="text-success" /> : <Copy aria-hidden="true" />}{copied ? '已复制' : '复制链接'}
      </Button>
  </SettingsDisclosure>
}

/** Someone is recovering the network with a recovery file; a manager here can stop it before it takes effect. */
/** `reopened`: a recovery whose reminder was put away, opened again from settings. */
export function RecoveryPendingCard({ reopened }: { reopened?: PendingRecovery }) {
  const device = useDevice()
  const { busy: action, error, run } = useGenerationAction(device.connectionGeneration)
  const busy = Boolean(action)
  // Either decision changes access, so both require confirmation, as on the phone.
  const [confirming, setConfirming] = useState<'confirm' | 'stop' | null>(null)
  const pending = device.pendingRecovery ?? reopened
  if (!pending) return null
  const changes = recoveryChanges(pending, device.directory?.members ?? [])
  return <ActionCard icon={ShieldAlert} tone="danger" title={recoveryCopy.pending} meta={recoveryCopy.effectiveIn(pending.effective_at_ms - device.nodeClockOffset)} actions={confirming || busy ? <>
    {/* Remount the confirmation row so focus lands on 取消 and a second press cannot confirm. */}
    <Button key={`cancel-${confirming ?? 'busy'}`} type="button" variant="ghost" autoFocus disabled={busy} onClick={() => setConfirming(null)}>取消</Button>
    <Button key={confirming ?? 'busy'} type="button" variant={confirming === 'stop' ? "danger" : "primary"} className={confirming === "stop" ? "" : undefined} disabled={busy} aria-busy={busy || undefined} onClick={() => void run(confirming === 'confirm' ? 'confirm' : 'stop', async ({ current }) => {
      const confirm = confirming === 'confirm'
      if (confirm) await device.approveRecovery(pending.checkpoint)
      else await device.vetoRecovery(pending.checkpoint)
      if (!current()) return
      toast(confirm ? recoveryCopy.confirmDone : recoveryCopy.stopDone, { tone: 'success' })
      setConfirming(null)
    })}><BusyIcon busy={busy} icon={confirming === 'stop' ? Hand : ShieldCheck} />{confirming === 'stop' ? recoveryCopy.stop : recoveryCopy.confirm}</Button>
  </> : <>
    <Button type="button" onClick={() => setConfirming('confirm')}><ShieldCheck aria-hidden="true" />{recoveryCopy.confirm}</Button>
    {device.pendingRecovery ? <Button type="button" variant="ghost" onClick={() => { device.dismissPendingRecovery(); toast(recoveryCopy.itsMeDone(pending.effective_at_ms - device.nodeClockOffset), { icon: Hourglass }) }}>{recoveryCopy.itsMe}</Button> : null}
    <Button type="button" variant="danger" onClick={() => setConfirming('stop')}><Hand aria-hidden="true" />{recoveryCopy.stop}</Button>
  </>}>
    {confirming || busy ? <div role="alert" className="grid gap-1 rounded-control bg-danger-subtle px-3 py-2">
      <p className="font-medium">{confirming === 'stop' ? recoveryCopy.stopAsk : recoveryCopy.confirmAsk}</p>
      <p className="text-sm text-secondary">{confirming === 'stop' ? recoveryCopy.stopNote : recoveryCopy.confirmNote}</p>
    </div> : changes.some(({ added }) => !added) ? <p className="text-sm text-secondary">{recoveryCopy.outIfNotStopped}</p> : null}
    {changes.length ? <ul className="grid gap-1">{changes.map(({ member, added }) => {
      const Icon = deviceIcon(member)
      const Change = added ? CirclePlus : CircleMinus
      return <li key={member.device_id} className="flex min-w-0 items-center gap-2">
        <Change role="img" aria-label={added ? '加入' : '移出'} className={cn('size-4 shrink-0', added ? 'text-warning' : 'text-danger')} />
        <Icon aria-hidden="true" className="size-4 shrink-0 text-secondary" />
        <span className={cn('truncate', !added && 'text-secondary line-through')}>{member.name}</span>
        {added ? <span className="shrink-0 rounded-control bg-warning-subtle px-1.5 text-sm text-warning">{recoveryCopy.added}</span>
          : member.device_id === device.identity?.deviceId ? <span className="shrink-0 rounded-control bg-surface-muted px-1.5 text-sm text-secondary">这个浏览器</span> : null}
      </li>
    })}</ul> : null}
    <InlineError error={error || null} />
  </ActionCard>
}

/** Atop every page while a recovery waits: a manager sees it anywhere, and one tap leads to its card in settings. */
export function RecoveryAlert() {
  const device = useDevice()
  const pending = device.pendingRecovery
  if (!pending) return null
  return <div className="mx-auto w-full max-w-(--page-width) shrink-0 px-4 pt-3 sm:px-6">
    <Link to="/settings" className="flex min-h-11 min-w-0 items-center gap-2.5 rounded-panel border border-danger-border bg-surface py-1.5 ps-1.5 pe-3  transition-colors hover:bg-danger-subtle">
      <span className="grid size-8 shrink-0 place-items-center rounded-control bg-danger-subtle text-danger  ring-danger-border"><ShieldAlert aria-hidden="true" className="size-4" /></span>
      <span className="min-w-0 flex-1 truncate font-medium">{recoveryCopy.pending}</span>
      <span className="shrink-0 text-sm text-danger tabular-nums">{recoveryCopy.effectiveIn(pending.effective_at_ms - device.nodeClockOffset)}</span>
      <ChevronRight aria-hidden="true" className="size-4 shrink-0 text-secondary" />
    </Link>
  </div>
}

/** Left after stopping a recovery: whoever started it holds the file, so a new password retires it. */
export function RotateHintCard({ onRotate }: { onRotate(): void }) {
  const device = useDevice()
  if (!device.rotateHint) return null
  return <ActionCard icon={ShieldAlert} title={recoveryCopy.leaked} actions={<>
    <Button type="button" variant="ghost" onClick={device.dismissRotateHint}>{recoveryCopy.later}</Button>
    <Button type="button" onClick={onRotate}>{recoveryCopy.rotate}</Button>
  </>}>
    <p className="flex items-center gap-2 text-sm text-secondary"><Hand aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.leakedNote}</p>
  </ActionCard>
}

/** Shared by creating and recovering: the sealed file, then the promise it is kept apart from its password. */
export function SaveRecoveryFile({ code, saved, onSaved, download, busy = false }: {
  code: string; saved: boolean; onSaved(saved: boolean): void; download?: { done: boolean; run(): void }; busy?: boolean
}) {
  const downloaded = saved || download?.done === true
  // The download button gives way to the file once it is down, and is disabled while it works; ticking the box is next.
  const box = useRef<HTMLButtonElement>(null)
  const settled = downloaded && !busy
  const wasSettled = useRef(settled)
  useEffect(() => { if (settled && !wasSettled.current) claimFocus(box.current); wasSettled.current = settled }, [settled])
  return <>
    <p className="flex items-center gap-2 text-secondary"><LifeBuoy aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.why}</p>
    {download ? <p className="flex items-center gap-2 text-secondary"><FileWarning aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.onlyCopy}</p> : null}
    {downloaded ? <p className="flex min-h-11 min-w-0 items-center gap-2 rounded-control bg-surface-muted/60 ps-3 text-sm">
      <CircleCheck aria-hidden="true" className="size-4 shrink-0 text-success" /><span className="sr-only">已下载 </span>
      {/* The code is what tells files apart; on a narrow screen the shared prefix gives way first. */}
      <span title={code ? recoveryFileStem(code) : undefined} className="flex min-w-0 flex-1 py-2 font-mono whitespace-nowrap">
        <span className="truncate text-secondary">{recoveryFileStem('')}</span><span className="font-medium tracking-wide">{code}</span>
      </span>
      {download ? <Button type="button" variant="ghost" disabled={busy} onClick={download.run}>重新下载</Button> : null}
    </p> : download ? <Button type="button" className="w-fit" disabled={busy} onClick={download.run}><Download aria-hidden="true" />下载恢复文件</Button> : <p className="text-sm text-secondary">{recoveryCopy.noCopy}</p>}
    <label className={cn('flex min-h-11 items-center gap-2', !downloaded && download && 'text-secondary')}><Checkbox aria-label={recoveryCopy.keptApart} ref={box} disabled={!downloaded && !!download || busy} checked={saved} onCheckedChange={next => { const checked = next === true;  onSaved(checked)  }} />{recoveryCopy.keptApart}</label>
  </>
}

/**
 * A new recovery file this page made and still holds: downloaded once on its own, offered again from a tap until the
 * person confirms it is kept apart from its password, which drops the copy.
 * `landing`: where the focus goes once confirming takes the file, and the box ticked, off the page.
 */
function UnsavedRecoveryFile({ landing }: { landing(): HTMLElement | null | undefined }) {
  const { unsavedRecovery: file, downloadUnsavedRecovery, forgetUnsavedRecovery } = useDevice()
  const [error, setError] = useState('')
  if (!file) return null
  return <>
    <SaveRecoveryFile code={file.code} saved={false} onSaved={(saved) => { if (saved) { try { forgetUnsavedRecovery(); landing()?.focus({ preventScroll: true }) } catch (cause) { setError(messageOf(cause)) } } }}
      download={{ done: file.attempted, run: () => { setError(''); downloadUnsavedRecovery().catch((cause) => setError(messageOf(cause))) } }} />
    <InlineError error={error || null} />
  </>
}

/** This browser's recovery while it waits on the Node, or once one of the devices it would replace stopped it. */
export function RecoveryWaiting() {
  const { recovery, pauseRecovery, dismissRecovery, unsavedRecovery, forgetUnsavedRecovery } = useDevice()
  const saving = useRef<HTMLElement>(null)
  if (recovery?.status === 'stopped') return <Panel icon={ShieldX} title={recoveryCopy.stopped}>
    <p className="text-secondary">{recoveryCopy.stoppedNote}</p>
    <Button type="button" className="w-fit justify-self-end" onClick={() => { forgetUnsavedRecovery(); dismissRecovery() }}>知道了</Button>
  </Panel>
  const at = recovery?.status === 'waiting' ? recovery.effectiveAt : null
  return <Panel icon={Hourglass} title={recoveryCopy.waiting}>
    {at === null ? null : <>
      <p role="status" className="flex items-center gap-2 text-lg font-medium tabular-nums"><WaitingDot />{recoveryCopy.left(at)}</p>
      <p className="flex items-center gap-2 text-secondary"><CalendarClock aria-hidden="true" className="size-4 shrink-0" /><time className="tabular-nums" dateTime={new Date(at).toISOString()}>{whenText(at)}</time>{recoveryCopy.autoEnter}</p>
    </>}
    <p className="flex items-center gap-2 text-secondary"><BellRing aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.managersSee}</p>
    <p className="flex items-center gap-2 text-secondary"><Laptop aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.closeOk}</p>
    {/* Saving the new file is a separate thing to do now, not part of the wait. */}
    {unsavedRecovery ? <section ref={saving} className="grid gap-3 border-t pt-4">
      <h3 className="flex items-center gap-2 font-medium"><FileKey aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.saveNew}</h3>
      <p className="flex items-center gap-2 text-sm text-secondary"><KeyRound aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.samePassword}</p>
      <UnsavedRecoveryFile landing={() => saving.current?.parentElement?.querySelector('h2')} />
    </section> : null}
    {at === null ? <Button type="button" variant="ghost" className="w-fit justify-self-start" onClick={pauseRecovery}>返回</Button> : null}
  </Panel>
}

/** After a recovery took effect, before anything else: its new file was downloaded unasked, so it gets confirmed here. */
export function RecoveredStep() {
  const { directory, finishRecovered, unsavedRecovery: file, savedRecovery, rotation, downloadUnsavedRecovery, forgetUnsavedRecovery } = useDevice()
  const code = useRecoveryCode(directory?.recovery_key)
  const [chosen, setSaved] = useState<boolean | null>(null)
  const unsettled = !file && rotation.pending
  // Confirmed while the recovery waited counts here too.
  const saved = !file && !unsettled && (chosen ?? savedRecovery !== null)
  const [error, setError] = useState('')
  // Ticking 已分开保存 drops the copy this page held for another download.
  return <Panel icon={FileKey} title={recoveryCopy.saveNew}>
    <p className="flex items-center gap-2 text-success"><CircleCheck aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.recovered}</p>
    {unsettled ? null : <SaveRecoveryFile code={file?.code ?? savedRecovery ?? code ?? ''} saved={saved} onSaved={(value) => { try { if (value) forgetUnsavedRecovery(); setSaved(value) } catch (cause) { setError(messageOf(cause)) } }}
      download={file ? { done: file.attempted, run: () => { setError(''); downloadUnsavedRecovery().catch((cause) => setError(messageOf(cause))) } } : undefined} />}
    {!file && !saved ? <RecoveryControls only="passphrase" /> : null}
    <InlineError error={error || null} />
    <Button type="button" className="w-fit justify-self-end" disabled={!saved} onClick={() => { forgetUnsavedRecovery(); finishRecovered() }}>完成</Button>
  </Panel>
}

/** After unlocking a recovery file: keep every device except the lost ones. */
export function RecoveryReview() {
  const device = useDevice()
  const review = device.review
  const { busy: action, error, run, cancel } = useGenerationAction(device.connectionGeneration)
  const busy = Boolean(action)
  const [lost, setLost] = useState<string[]>([])
  if (review?.kind !== 'recovery') return null
  return <Panel icon={ArchiveRestore} title={recoveryCopy.whichLost}>
    <fieldset disabled={busy} className="grid gap-2">
      {[...review.members].sort((a, b) => Number(b.device_id === review.requiredNode) - Number(a.device_id === review.requiredNode)).map((member) => {
        const required = member.device_id === review.requiredNode
        const Icon = deviceIcon(member)
        const gone = lost.includes(member.device_id)
        return <div key={member.device_id} className="flex min-h-12 items-center gap-2 rounded-control bg-surface-muted/60 px-3">
          <Icon aria-hidden="true" className="size-4 shrink-0 text-secondary" />
          <span className="grid min-w-0 flex-1 py-1.5">
            <span className={cn('truncate', gone && 'text-secondary line-through')}>{member.name}</span>
            {gone ? <span className="text-sm text-danger">{recoveryCopy.removeAfterEffective}</span> : null}
          </span>
          {required ? <span className="text-sm text-secondary">当前连接</span>
            : <label className="-me-3 flex min-h-11 cursor-pointer items-center gap-2 px-3 text-sm">丢了<Switch checked={gone} onCheckedChange={next => { const checked = next === true;  setLost(checked ? [...lost, member.device_id] : lost.filter((id) => id !== member.device_id))  }} /></label>}
        </div>
      })}
    </fieldset>
    <p className="flex items-center gap-2 text-sm text-secondary"><Hourglass aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.delay}</p>
    <p className="flex items-center gap-2 text-sm text-secondary"><Download aria-hidden="true" className="size-4 shrink-0" />会下载新的恢复文件，生效后旧文件作废</p>
    <InlineError error={error || null} />
    <div className="flex flex-wrap justify-between gap-2">
      <Button type="button" variant="ghost" className="-ms-3" onClick={() => { cancel(); device.cancelSensitive() }}>取消</Button>
      <Button type="button" disabled={busy} onClick={() => void run('recover', ({ rebind }) => device.confirmRecovery(review.members.filter((member) => member.device_id === review.requiredNode || !lost.includes(member.device_id)), rebind))}><BusyIcon busy={busy} />找回</Button>
    </div>
    {busy ? <p className="text-sm text-secondary">{recoveryCopy.cancelLate}</p> : null}
  </Panel>
}

/** Find devices again with the recovery file (connection page only), or re-seal that file with a new password. */
/** `asked`: how often the reminder beside it asked for the password form; each ask opens it. */
export function RecoveryControls({ only, asked = 0 }: { only?: 'restore' | 'passphrase'; asked?: number }) {
  const device = useDevice()
  const localEntry = device.localSetup?.entry
  const target = device.ready?.entry || device.entry || localEntry
  const { busy: action, error, run, clear } = useGenerationAction(device.connectionGeneration)
  // A password change and its outcome outlive a reconnect, which unmounts this form.
  const { rotation } = device
  const [replacing, setReplacing] = useState(false)
  const [replaceError, setReplaceError] = useState('')
  const busy = Boolean(action) || replacing || rotation.busy
  const unsettled = rotation.pending && !busy
  async function replace(work: () => Promise<void>) {
    if (replacing) return
    setReplacing(true); setReplaceError('')
    try { await work() } catch (cause) { setReplaceError(messageOf(cause, '换密码')) } finally { setReplacing(false) }
  }
  const [password, setPassword] = useState('')
  const [tried, setTried] = useState(false)
  const [mismatch, setMismatch] = useState(false)
  const [open, setOpen] = useState(only)
  useEffect(() => { if (asked) setOpen('passphrase') }, [asked])
  // Opened from the reminder: the form may sit below the fold on a phone.
  useEffect(() => { if (asked && open === 'passphrase') document.getElementById(PASSWORD_FORM)?.scrollIntoView({ block: 'center' }) }, [asked, open])
  const row = useRef<HTMLButtonElement>(null)
  const fold = useRef<HTMLElement>(null)
  // Folding the form away takes the focused control with it; its row takes the focus back.
  function close() {
    setOpen(undefined)
    const active = document.activeElement
    if (!active || active === document.body || fold.current?.contains(active)) row.current?.focus({ preventScroll: true })
  }
  if (device.review?.kind === 'recovery') return <RecoveryReview />
  // In settings the password is a row that folds its form out below itself; alone, a form stands as a card.
  const frame = (icon: LucideIcon, title: string, body: ReactNode, id?: string) => only ? <Panel icon={icon} title={title}>{body}</Panel> : <section ref={fold} id={id} className="grid gap-4 px-4 pt-1 pb-4 sm:ps-15">{body}</section>
  const restoreForm = open === 'restore' ? frame(ArchiveRestore, recoveryCopy.restoreTitle, <>
      <p className="text-sm text-secondary">{recoveryCopy.scope}</p>
      <form className="grid gap-4" noValidate onChange={clear} onSubmit={(event) => {
        event.preventDefault(); const form = event.currentTarget
        void run('restore', async ({ rebind }) => {
          let work: Promise<void>
          try {
            const address = field(form, 'address').trim(), device_id = field(form, 'device_id').trim()
            const auto = !target && !address && !device_id
            if (!auto && (!address || !device_id)) throw new Error(`还没填完要连的节点。在“${target ? recoveryCopy.connectTo : recoveryCopy.manual}”里填好。`)
            work = device.beginRecovery({ file: fileOf(form), password: field(form, 'password'), name: field(form, 'name'), entry: auto ? null : parseEntry({ address, device_id }) }, rebind)
          }
          finally { clearPasswords(form) }
          await work
        })
      }}><fieldset disabled={busy || !!device.review} className="grid gap-4">
        <div className="grid gap-1.5 text-sm font-medium">恢复文件<FilePicker name="bundle" accept="application/json,.json" required /></div>
        <div ><PasswordInput label="恢复密码" name="password" autoComplete="off" required /></div>
        <div ><Input label="这个浏览器叫什么？" name="name" required maxLength={128} defaultValue={defaultBrowserName()} /></div>
        {/* With no address yet, the Nodes the file lists are tried; typing one is the fallback. */}
        {target ? null : <p className="text-sm text-secondary">{recoveryCopy.autoTargetHint}</p>}
        <Details label={target ? recoveryCopy.connectTo : recoveryCopy.manual}>
          <div ><Input label="访问地址" type="url" name="address" required={!!target} defaultValue={target ? entryAddress(target) : ''} /></div>
          <div ><Input label="设备编号" className="font-mono" name="device_id" required={!!target} pattern="[a-f0-9]{64}" defaultValue={target?.device_id || ''} autoComplete="off" spellCheck={false} /></div>
        </Details>
        <InlineError error={error || null} />
        <div className="flex flex-wrap justify-end gap-2"><Button type="submit" aria-busy={busy || undefined}><BusyIcon busy={busy} />下一步</Button></div>
      </fieldset></form>
    </>) : null
  const passphraseForm = open === 'passphrase' && !unsettled ? frame(KeyRound, recoveryCopy.rotate, <>
      <p className="text-sm text-secondary">{recoveryCopy.replaceHint}</p>
      {/* A failed try keeps what was typed; a change to any field takes the old error away. */}
      <form className="grid gap-4" noValidate onChange={() => { setReplaceError(''); device.clearRotationError(); setMismatch(false) }} onSubmit={(event) => {
        event.preventDefault(); const form = event.currentTarget
        // As when creating: a weak one gets its own reason first, so only a usable one is held against its retyping.
        const again = form.elements.namedItem('confirm_password') as HTMLInputElement
        if (passwordStrength(field(form, 'password')).level !== 'weak' && again.value !== field(form, 'password')) { setMismatch(true); again.focus(); return }
        void replace(async () => {
          const file = fileOf(form)
          if (!field(form, 'old_password')) throw new Error('还没输入旧密码。')
          setTried(true)
          await device.replaceRecoveryFile({ file, oldPassword: field(form, 'old_password'), password: passphrase(field(form, 'password')) })
          clearPasswords(form); setPassword(''); setTried(false)
          if (!only) close()
        })
      }}><fieldset disabled={busy || !!device.review} className="grid gap-4">
        <div className="grid gap-1.5 text-sm font-medium">恢复文件<FilePicker name="bundle" accept="application/json,.json" required /></div>
        <div ><PasswordInput label={recoveryCopy.oldPassword} name="old_password" autoComplete="off" required /></div>
        <div className="grid gap-1.5">
          <div ><PasswordInput label={recoveryCopy.newPassword} name="password" autoComplete="new-password" required aria-describedby="new-password-strength" onChange={(event) => setPassword(event.target.value)} /></div>
          <PasswordStrength id="new-password-strength" password={password} tried={tried} />
        </div>
        <PasswordInput label={passwordCopy.again} name="confirm_password" autoComplete="new-password" required error={mismatch ? passwordCopy.mismatch : undefined} />
        <InlineError error={replaceError || rotation.error || null} />
        <div className="flex flex-wrap justify-end gap-2">{!only ? <Button type="button" variant="ghost" onClick={close}>取消</Button> : null}<Button type="submit" aria-busy={busy || undefined}><BusyIcon busy={busy} icon={Download} />换密码并下载新文件</Button></div>
      </fieldset></form>
    </>, PASSWORD_FORM) : null
  const outcome = unsettled ? frame(KeyRound, recoveryCopy.rotatePending, <>
      <InlineError error={rotation.error || replaceError || null} />
      <Button type="button" className="w-fit justify-self-end" onClick={() => void replace(async () => { await device.resumeRotation(); setPassword(''); setTried(false); if (!only) close() })}>{recoveryCopy.rotateResume}</Button>
    </>) : rotation.done ? <p role="status" className={only ? 'text-sm text-success' : 'px-4 py-3 text-sm text-success'}>{recoveryCopy.replaced}</p>
    : !passphraseForm && rotation.error ? <InlineError className="px-4 py-3" error={rotation.error} /> : null
  const unsaved = device.unsavedRecovery && !device.recovered ? <section className="grid gap-3 px-4 pt-1 pb-4 sm:ps-15"><UnsavedRecoveryFile landing={() => row.current} /></section> : null
  if (only) return <div className="grid gap-4">{restoreForm}{passphraseForm}{only === 'passphrase' ? outcome : null}</div>
  // Finding devices again lives on the connection page: here it would start a real two-day recovery against this person's own devices.
  return <>
    <SettingsRow ref={row} icon={KeyRound} label={securityCopy.password} expanded={open === 'passphrase'} className={open === 'passphrase' ? 'border-b-0' : undefined} onClick={() => setOpen(open === 'passphrase' ? undefined : 'passphrase')}>
      {device.recoverySince ? <time className="tabular-nums" dateTime={new Date(device.recoverySince).toISOString()}>{securityCopy.changedOn(device.recoverySince)}</time> : null}
    </SettingsRow>
    {passphraseForm}
    {outcome}
    {unsaved}
  </>
}
