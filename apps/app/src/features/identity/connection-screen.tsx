import { AuthPage,claimFocus,Details,EmptyState,InlineError,Panel,PasswordInput,SafetyCode,Skeleton,Steps } from '@/components/arc/product-kit'
import { localCopy } from '@/features/workspace/local-session'
import { defaultBrowserName,defaultComputerName,lastBrowserName,rememberBrowserName } from '@/lib/device-name'
import { webPlatform } from '@/lib/platform'
import { cn } from '@/lib/utils'
import { primaryLane } from '@vibeface/client/identity/connection-lane.ts'
import { notJoined,removedText,useDevice } from '@vibeface/client/identity/context.tsx'
import { joinCopy,manualCopy,passwordCopy,recoveryCopy,startCopy } from '@vibeface/client/identity/copy.ts'
import { APP_ORIGIN,PUBLIC_GATEWAY } from '@vibeface/client/lib/entrances.ts'
import { spentInvite,spentInviteText } from '@vibeface/client/lib/errors.ts'
import { entryAddress,entryKey,messageOf,parseEntry } from '@vibeface/client/lib/node.ts'
import { passphrase,passwordStrength,recoveryCode } from '@vibeface/client/lib/secure.ts'
import { joinTicket } from '@vibeface/client/lib/transport.ts'
import { useGenerationAction } from '@vibeface/client/lib/use-generation-action.ts'
import { addressName,hostOf } from '@vibeface/client/workspace/labels.ts'
import { Button } from '@vibeface/uiarc/button/button.tsx'
import { Input } from '@vibeface/uiarc/input/input.tsx'
import { Textarea } from '@vibeface/uiarc/textarea/textarea.tsx'
import { Archive,ArchiveRestore,Camera,CircleCheck,CirclePlus,FileKey,Hourglass,KeyRound,Laptop,LifeBuoy,Link2,LoaderCircle,LogIn,MessageSquareLock,MonitorSmartphone,MonitorX,QrCode,RotateCcw,Settings2,ShieldAlert,ShieldCheck,X } from 'lucide-react'
import { useEffect,useRef,useState,type FormEvent,type ReactNode } from 'react'
import { CopyDiagnostics,GatewayForm } from './device-controls'
import { startOnboarding } from './onboarding-flag'
import { PasswordStrength,RecoveryControls,RecoveryReview,RecoveryWaiting,SaveRecoveryFile } from './recovery-controls'

const NOT_JOINED = notJoined(webPlatform.self)
const BROWSER_REMOVED = removedText(webPlatform.self)

type Lane = 'local' | 'invite' | 'saved' | 'recovery'
type Purpose = 'empty' | 'link' | 'invalid'
const value = (form: HTMLFormElement, key: string) => { const field = form.elements.namedItem(key); return field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement ? field.value : '' }

/** `decodes`: whether the ticket in it reads as one, checked as it is pasted, as on the phone. */
function purposeOf(invitation: string, decodes: (link: string) => boolean): Purpose {
  if (!invitation.trim()) return 'empty'
  return joinTicket(invitation) && decodes(invitation) ? 'link' : 'invalid'
}

type Detector = { detect(source: HTMLVideoElement): Promise<Array<{ rawValue: string }>> }
const detectorClass = () => (globalThis as { BarcodeDetector?: new (options: { formats: string[] }) => Detector }).BarcodeDetector
const canScan = () => typeof navigator !== 'undefined' && Boolean(navigator.mediaDevices?.getUserMedia) && Boolean(detectorClass())
/** A phone or tablet, whose camera faces the code; on a desktop pasting leads and scanning steps aside. */
const touchFirst = () => typeof matchMedia === 'function' && matchMedia('(pointer: coarse)').matches

/** Reads a join QR code with the camera; only the ticket is kept, any address in it is ignored. */
function Scanner({ onTicket, onCancel }: { onTicket(ticket: string): void; onCancel(): void }) {
  const video = useRef<HTMLVideoElement>(null)
  const [error, setError] = useState('')
  useEffect(() => {
    let live = true, stream: MediaStream | null = null, timer: ReturnType<typeof setTimeout> | undefined
    const Detector = detectorClass()!
    const detector = new Detector({ formats: ['qr_code'] })
    const tick = async () => {
      if (!live || !video.current) return
      try {
        for (const code of await detector.detect(video.current)) {
          const ticket = joinTicket(code.rawValue)
          if (ticket) { onTicket(ticket); return }
        }
      } catch {}
      timer = setTimeout(() => void tick(), 250)
    }
    navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' }, audio: false }).then(async (media) => {
      if (!live || !video.current) { media.getTracks().forEach(track => track.stop()); return }
      stream = media; video.current.srcObject = media
      await video.current.play()
      void tick()
    }).catch(() => { if (live) setError('没能打开相机，可把链接粘贴到这里') })
    return () => { live = false; clearTimeout(timer); stream?.getTracks().forEach(track => track.stop()) }
  }, [])
  return <div className="grid gap-3">
    {error ? <InlineError error={error} /> : <video ref={video} className="aspect-square w-full rounded-control bg-black object-cover" playsInline muted aria-label="对准二维码" />}
    <Button type="button" variant="ghost" className="-ms-3 w-fit" onClick={onCancel}>{joinCopy.pasteInstead}</Button>
  </div>
}


function Removed({ busy, run }: { busy: boolean; run: Run }) {
  const device = useDevice()
  const commands = <Details><a href="https://github.com/leaperone/vibeface/blob/main/packages/docs/deployment.md" target="_blank" rel="noreferrer" className="underline">用命令行重新加入</a></Details>
  // On its own local page the rejoin first opens this computer, then carries on there.
  const setup = device.localSetup?.kind === 'initialized' && device.localSetup.removed ? device.localSetup : null
  const here = Boolean(setup)
  const canRejoin = device.removedLocally || Boolean(setup?.local_launch)
  return <Panel icon={MonitorX} title={here || device.removedLocally ? '这个节点已被移出' : '所连的节点已被移出'}>
    {canRejoin ? <>
      <p className="text-secondary">点重新加入，再用已有设备的加入链接把它加回来</p>
      <p className="flex items-center gap-2 text-sm text-secondary"><Archive aria-hidden="true" className="size-4 shrink-0" />旧数据改名保留，不会删除</p>
      <Button type="button" className="w-fit justify-self-end" disabled={busy} onClick={() => void run('rejoin', ({ rebind }) => device.rejoin(rebind))}>{busy ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : <RotateCcw aria-hidden="true" />}重新加入</Button>
      {commands}
    </> : <>
      {here ? null : <p className="text-secondary">在它的本机页面点“重新加入”。</p>}
      {commands}
    </>}
  </Panel>
}

/** The code appears once the device that sent the link shows its own, so until then the next step is over there. */
function JoinCode({ code, admin }: { code?: string; admin?: string }) {
  if (!code) return <p role="status" className="flex items-center gap-2 text-secondary"><LoaderCircle aria-hidden="true" className="size-4 shrink-0 animate-spin" />{joinCopy.showCode}</p>
  return <>
    <p role="status" className="flex items-center gap-2 text-secondary"><Hourglass aria-hidden="true" className="size-4 shrink-0" />{joinCopy.compareCode(admin)}</p>
    <SafetyCode code={code} />
  </>
}

/** The Node's own join: it shows the short code the manager compares before approving. */
function NodeJoin() {
  const device = useDevice()
  const joining = device.nodeJoining!
  const [cancelling, setCancelling] = useState(false)
  return <Panel icon={Hourglass} title={joining.status === 'joined' ? '已加入' : joinCopy.waiting}>
    {joining.status === 'joined' ? <p className="flex items-center gap-2 text-success"><CircleCheck aria-hidden="true" className="size-4 shrink-0" />正在打开这个节点</p> : <>
      {joining.code ? <Reached /> : null}
      <JoinCode code={joining.code} admin={joining.admin} />
      <Button type="button" variant="ghost" className="-ms-3 w-fit" disabled={cancelling} onClick={() => { setCancelling(true); device.cancelNodeJoin().catch(() => setCancelling(false)) }}>
        {cancelling ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : null}{cancelling ? '正在取消' : '取消'}
      </Button>
    </>}
  </Panel>
}


/**
 * The device ID of the Node at the access address: it fills in a manual address that is that Node's own. The page or
 * the person chose that Node, unless it is the official public node, which is nobody's device.
 */
function useGatewayNode(gateway: string) {
  const [deviceId, setDeviceId] = useState('')
  useEffect(() => {
    let live = true
    setDeviceId('')
    if (gateway !== PUBLIC_GATEWAY && typeof fetch === 'function') fetch(new URL('/api/info', gateway), { cache: 'no-store', credentials: 'omit' })
      .then(response => response.ok ? response.json() : null)
      .then(info => { if (live) setDeviceId(typeof info?.device_id === 'string' ? info.device_id : '') })
      .catch(() => {})
    return () => { live = false }
  }, [gateway])
  return deviceId
}

const sameOrigin = (address: string, origin: string) => { try { return new URL(address).origin === origin } catch { return false } }

/** Opened from the Home Screen: iOS keeps such an app's storage apart from Safari's. */
const standalone = () => typeof window !== 'undefined' && (window.matchMedia?.('(display-mode: standalone)').matches || (navigator as { standalone?: boolean }).standalone === true)

/** `lane`: the way in to show first, as the join page does. */
export function ConnectionScreen({ lane: firstLane }: { lane?: Lane } = {}) {
  const device = useDevice()
  const gatewayNode = useGatewayNode(device.gateway)
  // The official page has no Node of its own, and the public node it reaches is nobody's device, so it only opens join links.
  const official = globalThis.location?.origin === APP_ORIGIN
  const { busy: action, error, run, setError } = useGenerationAction(device.connectionGeneration)
  const busy = Boolean(action)
  const [notice, setNotice] = useState('')
  const [invitation, setInvitation] = useState(device.initialInvitation)
  const [lane, setLane] = useState<Lane | null>(firstLane ?? null)
  const [names, setNames] = useState<Names | null>(null)
  // A computer not set up yet first asks whether it starts a network or joins one.
  const [creating, setCreating] = useState(false)
  // Going back from the password keeps what was typed.
  const [draftNames, setDraftNames] = useState<Names | null>(null)
  const [scanning, setScanning] = useState(false)
  const scannable = canScan()
  const scanFirst = scannable && touchFirst()
  const savedName = device.localSetup?.kind === 'initialized' ? device.entryName(device.localSetup.entry) : ''
  const computerName = savedName || '这个节点'
  const removed = device.error === BROWSER_REMOVED
  // A computer in use opens fully only for a browser already in; any other browser joins, or just manages it from here.
  const localSetup = device.localSetup
  const memberHere = localSetup?.kind === 'initialized' && device.entries.some((item) => entryKey(item) === entryKey(localSetup.entry))
  const local = !localSetup ? 'none' : localSetup.kind === 'uninitialized' || memberHere ? 'open' : 'join'
  const suggested = primaryLane({ hasInvitation: Boolean(device.initialInvitation), savedCount: device.entries.length, local, rejoined: device.rejoined, removed })
  const active = lane ?? suggested
  // The ticket decoder loads with this browser's key; until then only the link's shape is checked.
  const purpose = purposeOf(invitation, (link) => !device.identity || device.linkTarget(link) !== null)
  const usable = !!device.identity && !['blocked', 'key_lost', 'initializing', 'removed', 'restarting'].includes(device.phase)
  const thisComputer = device.localSetup?.kind === 'uninitialized'
  const linking = busy || ['connecting', 'reconnecting'].includes(device.phase)
  // The official page waits for a link a Node sent; someone with no link, no saved address and no past membership may have no Node yet.
  const newcomer = official && !removed && !device.initialInvitation && !device.entries.length && purpose !== 'link' && !scanning
  // A newly opened link replaces whatever is here, including a spent one, and the failure that came with it.
  useEffect(() => { if (device.initialInvitation) { setInvitation(device.initialInvitation); setError(''); setNotice('') } }, [device.initialInvitation])
  // A link is single-use: once its request ends without joining, offering 继续 again only leads to "已用过".
  const wasJoining = useRef(false)
  useEffect(() => {
    if (device.joining) wasJoining.current = true
    else if (wasJoining.current) { wasJoining.current = false; if (!device.ready) setInvitation('') }
  }, [device.joining, device.ready])

  // A used or expired link says so as it opens, before the name and 加入; no answer leaves the form as it is.
  const checkable = purpose === 'link' && usable && !device.joining && !device.nodeJoining
  useEffect(() => {
    if (!checkable) return
    let live = true
    const generation = device.connectionGeneration()
    void device.checkInvite(invitation).then((state) => {
      // A join that just ended spent the link too; its own reason (say, 拒绝) stays, not 已用过.
      if (live && generation === device.connectionGeneration() && (state === 'used' || state === 'expired')) { setInvitation(''); setError((current) => current || spentInviteText) }
    })
    return () => { live = false }
  }, [invitation, checkable, thisComputer])

  function chooseLane(next: Lane) {
    if (!device.entry || next !== 'recovery') device.disconnect()
    setLane(next)
  }
  function submitInvitation(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const form = event.currentTarget
    void run('join', async ({ current, rebind }) => {
      setNotice('')
      try {
        if (!thisComputer) { rememberBrowserName(value(form, 'name')); return await device.join(invitation, value(form, 'name'), rebind) }
        // The entry spent the invite on the cancelled request, so it cannot be used again.
        if (await device.joinThisComputer(invitation, value(form, 'name'), rebind) === 'cancelled' && current()) { setInvitation(''); setNotice('已取消。这条链接已用过，要加入就在已有设备上重新添加。') }
      } catch (cause) {
        // A spent link only fails again, so the field opens for a new one.
        if (current() && cause instanceof Error && spentInvite.test(cause.message)) setInvitation('')
        throw cause
      }
    })
  }

  // Not being, or no longer being, one of my devices is a state to explain, not an error.
  const membership = device.error === NOT_JOINED || device.error === BROWSER_REMOVED ? device.error : ''
  const deviceError = membership ? '' : device.error
  const quiet = notice || (!error ? membership : '')
  const failed = Boolean(error || deviceError && device.phase !== 'reconnecting')
  const alert = failed ? <InlineError error={error || deviceError} />
    : quiet ? <p role="status" className="flex items-center gap-2 rounded-control bg-surface-muted/60 px-3 py-2 text-sm text-secondary">{quiet === membership ? <MonitorX aria-hidden="true" className="size-4 shrink-0" /> : null}{quiet}</p> : null
  const focused = Boolean(device.review || device.joining || device.nodeJoining || device.recovery)
  const setup = device.localSetup?.kind === 'uninitialized'
  const choosing = active === 'local' && setup && !names && !creating
  const step = active === 'local' && setup && !focused ? (names ? 2 : creating ? 1 : null) : device.review?.kind === 'bootstrap' ? 3 : null
  const other = !focused && usable && !(active === 'local' && setup && (names || creating)) ? <div role="group" aria-label="其他方式" className="border-t pt-4">
    <div className="-ms-3 flex flex-wrap gap-x-2 text-secondary">
      {active !== 'local' && device.localSetup ? <Button variant="ghost" type="button" onClick={() => { if (setup) setCreating(true); chooseLane('local') }}>{setup ? <CirclePlus aria-hidden="true" /> : <Laptop aria-hidden="true" />}{setup ? startCopy.create : local === 'open' ? computerName : localCopy.manage}</Button> : null}
      {active !== 'saved' && device.entries.length > 0 && !removed ? <Button variant="ghost" type="button" onClick={() => chooseLane('saved')}><MonitorSmartphone aria-hidden="true" />用过的地址</Button> : null}
      {active !== 'invite' && !choosing ? <Button variant="ghost" type="button" onClick={() => chooseLane('invite')}><Link2 aria-hidden="true" />{joinCopy.byLink}</Button> : null}
      {active !== 'recovery' ? <Button variant="ghost" type="button" onClick={() => chooseLane('recovery')}><ArchiveRestore aria-hidden="true" />{recoveryCopy.restoreTitle}<span className="text-sm font-normal">{recoveryCopy.whenLost}</span></Button> : null}
    </div>
  </div> : null

  let body: ReactNode
  // The join card holds its own failure, next to where a new link goes in.
  let alertInBody = false
  if (device.phase === 'blocked') body = <EmptyState icon={ShieldAlert} title="在节点本机打开，或用加入链接" />
  else if (device.phase === 'key_lost') body = <Panel icon={ShieldAlert} title={joinCopy.rejoinTitle}>
    <p className="text-secondary">这个浏览器保存的登录信息不见了。</p>
    <Button type="button" className="w-fit justify-self-end" disabled={busy} onClick={() => void run('replace-key', device.replaceLostKey)}>{joinCopy.restart}</Button>
  </Panel>
  else if (device.phase === 'removed') body = <Removed busy={busy} run={run} />
  else if (device.phase === 'restarting') body = <Panel icon={LoaderCircle} busy title="正在重新开始">
    <p className="text-secondary">旧数据已改名保留。这个节点重启好后，用加入链接把它加回来。</p>
  </Panel>
  else if (device.recovery) body = <RecoveryWaiting />
  else if (device.nodeJoining) body = <NodeJoin />
  else if (device.review?.kind === 'bootstrap') body = <RecoveryStep busy={busy} run={run} />
  else if (device.review) body = <RecoveryReview />
  else if (device.joining) body = <BrowserJoin />
  else if (choosing) body = <StartChoice onCreate={() => setCreating(true)} onJoin={() => chooseLane('invite')} />
  else if (active === 'local' && setup && !names) body = <NamesStep initial={draftNames} onNext={setNames} onBack={() => setCreating(false)} />
  else if (active === 'local' && setup && names) body = <PasswordStep busy={busy || linking} disabled={!usable} names={names} onBack={() => { setDraftNames(names); setNames(null) }} run={run} />
  else if (active === 'local' && device.localSetup) body = <Panel icon={Laptop} title={device.localSetup.kind === 'initialized' ? computerName : '这个节点'}>
    {device.localSetup.kind !== 'initialized' ? <p className="text-secondary">用已有设备的加入链接，或恢复文件</p>
      : local === 'open' ? <Button type="button" className="w-full sm:w-fit sm:justify-self-end" disabled={linking || !usable} onClick={() => void run('open-local', ({ rebind }) => device.openLocalAccess(rebind))}><LogIn aria-hidden="true" />打开</Button>
      : <>
        <p className="flex items-center gap-2 text-secondary"><MessageSquareLock aria-hidden="true" className="size-4 shrink-0" />{localCopy.note}</p>
        {device.localSetup.local_launch ? <Button type="button" variant="secondary" className="w-full sm:w-fit sm:justify-self-end" disabled={linking || !usable} onClick={() => void run('open-local', ({ rebind }) => device.openLocalAccess(rebind))}><Settings2 aria-hidden="true" />{localCopy.manage}</Button> : null}
      </>}
  </Panel>
  else if (active === 'saved') body = <Panel icon={MonitorSmartphone} title="用过的地址">
    <ul className="grid gap-1">{device.entries.map((entry) => {
      const name = device.entryName(entry) || addressName(entryAddress(entry)), host = hostOf(entryAddress(entry))
      return <li key={entryKey(entry)} className="flex min-h-11 items-center rounded-control bg-surface-muted/60">
        <Button type="button" variant="ghost" className="h-auto min-w-0 flex-1 justify-start" title={entryAddress(entry)} disabled={linking || !usable} onClick={() => void run('connect', ({ rebind }) => device.connect(entry, rebind))}>
          <span className="truncate">{name}{host && host !== name ? <span className="ms-2 text-sm text-secondary">{host}</span> : null}</span>
        </Button>
        <Button type="button" variant="ghost" size="md" className="shrink-0" aria-label={`移除 ${name}`} title="移除" disabled={linking} onClick={() => {
          try { device.removeEntry(entry); if (device.entries.length === 1) setLane(null) } catch (cause) { setError(messageOf(cause)) }
        }}><X aria-hidden="true" /></Button>
      </li>
    })}</ul>
  </Panel>
  else if (active === 'recovery') body = usable ? <RecoveryControls only="restore" /> : null
  else {
    alertInBody = true
    body = <Panel icon={official ? QrCode : Link2} title={official ? '扫码加入' : thisComputer ? '把这个节点加入我的网络' : removed ? '重新加入' : '加入我的设备'}>
      {/* A failure or the removal notice already says where to go next. */}
      {failed || removed ? null : <p className="-mt-2 text-sm text-secondary">{joinCopy.linkSource(official && !thisComputer ? '你的节点' : undefined)}</p>}
      {alert}
      {scanning && purpose !== 'link' ? <Scanner onTicket={(ticket) => { setInvitation(ticket); setScanning(false) }} onCancel={() => setScanning(false)} /> : <form className="grid gap-4" onSubmit={submitInvitation}>
        <fieldset disabled={linking || !usable} className="grid gap-4">
          {purpose !== 'link' && scanFirst ? <Button type="button" className="w-fit" onClick={() => setScanning(true)}><Camera aria-hidden="true" />{joinCopy.scan}</Button> : null}
          {purpose === 'empty' || purpose === 'invalid' ? <>
            <Textarea label="加入链接" ref={scanFirst ? undefined : claimFocus} className="resize-none field-sizing-fixed font-mono" name="invitation" required value={invitation} aria-label="加入链接" aria-invalid={purpose === 'invalid' || undefined} autoComplete="off" spellCheck={false} placeholder={scanFirst ? joinCopy.paste : joinCopy.pasteFirst} onChange={(event) => setInvitation(event.target.value)} />
            {purpose === 'invalid' ? <InlineError error={joinCopy.notLink} /> : null}
            {scannable && !scanFirst ? <Button type="button" variant="ghost" className="-ms-3 w-fit" onClick={() => setScanning(true)}><Camera aria-hidden="true" />{joinCopy.scan}</Button> : null}
          </> : <p className="flex min-h-11 items-center gap-2 rounded-control bg-surface-muted/60 ps-3">
            <Link2 aria-hidden="true" className="size-4 shrink-0 text-secondary" />
            <span className="min-w-0 flex-1 truncate">{joinCopy.linkFilled}</span>
            <Button ref={claimFocus} type="button" variant="ghost" onClick={() => setInvitation('')}>换一个</Button>
          </p>}
          {thisComputer
            ? <div ><Input label="这个节点叫什么？" name="name" required maxLength={128} autoComplete="off" defaultValue={defaultComputerName()} /></div>
            : <div ><Input label="这个浏览器叫什么？" name="name" required maxLength={128} autoComplete="off" defaultValue={lastBrowserName() || defaultBrowserName()} /></div>}
          {purpose === 'link' ? <Button type="submit" className="w-fit justify-self-end" aria-busy={linking || undefined}>{linking ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : null}{linking ? joinCopy.joining : joinCopy.join}</Button> : null}
        </fieldset>
      </form>}
      {newcomer ? <div className="grid justify-items-start gap-0.5 text-sm text-secondary">
        <p className="font-medium">{joinCopy.noComputer}</p>
        <a href={joinCopy.installGuide} target="_blank" rel="noopener noreferrer" className="hit-area relative font-medium text-foreground underline underline-offset-4">{joinCopy.installFirst}</a>
      </div> : null}
    </Panel>
  }

  return <AuthPage header={<>
    {standalone() && !device.entries.length && !focused ? <p className="text-sm text-secondary">主屏幕上的 Vibeface 需要单独加入一次</p> : null}
    {step ? <Steps step={step} /> : null}
  </>}>
    {linking && !focused ? <p role="status" className="flex items-center gap-2 text-sm text-info"><LoaderCircle aria-hidden="true" className="size-4 animate-spin" />{device.queued ? `排队中，第 ${device.queued} 位` : device.phase === 'reconnecting' ? '正在重连' : '连接中'}</p> : null}
    {alertInBody ? null : alert}
    {device.phase === 'initializing' ? <Skeleton className="h-48" /> : body}
    {other}
    {device.identity && !focused && step !== 2 ? <Details key={step ?? active}>
      {alertInBody && !official && !thisComputer ? <p>在新节点的电脑或服务器上运行 <code>vibeface join</code> 加这条链接。</p> : null}
      <CopyDiagnostics lines={[['这个浏览器', device.identity.deviceId]]} />
      {usable ? <Details label="手动填写地址">
        <form className="grid gap-3" noValidate onSubmit={(event) => {
          event.preventDefault()
          const form = event.currentTarget, address = value(form, 'address')
          const deviceId = value(form, 'device_id').trim() || (sameOrigin(address, device.gateway) ? gatewayNode : '')
          void run('connect', ({ rebind }) => device.connect(parseEntry({ address, device_id: deviceId }), rebind))
        }}>
          <fieldset disabled={linking} className="grid gap-3">
            <div ><Input label="访问地址" key={device.gateway} type="url" name="address" defaultValue={device.gateway} /></div>
            <div ><Input label="设备编号" className="font-mono" name="device_id" placeholder={gatewayNode ? manualCopy.optional : undefined} autoComplete="off" autoCapitalize="none" spellCheck={false} /></div>
            <p className="-mt-1 text-secondary">{manualCopy.where}</p>
            <Button type="submit" variant="secondary" className="w-fit">连接</Button>
          </fieldset>
        </form>
      </Details> : null}
      {usable ? <GatewayForm /> : null}
    </Details> : null}
  </AuthPage>
}

type Names = { computer: string; browser: string }

/** Two equal ways on for a computer not set up yet: a second computer joins the first instead of starting another network. */
function StartChoice({ onCreate, onJoin }: { onCreate(): void; onJoin(): void }) {
  const option = (id: string, Icon: typeof Link2, title: string, note: string, onClick: () => void) => <Button type="button" variant="secondary" aria-label={title} aria-describedby={id} className="h-auto flex-col items-start justify-start gap-3 whitespace-normal text-start" onClick={onClick}>
    <span className="grid size-9 shrink-0 place-items-center rounded-panel bg-surface-muted text-secondary  "><Icon aria-hidden="true" className="size-5" /></span>
    <span className="grid gap-0.5"><span className="text-lg font-medium">{title}</span><span id={id} className="text-sm font-normal text-secondary">{note}</span></span>
  </Button>
  return <div role="group" aria-label="开始使用" className="grid gap-3 sm:grid-cols-2">
    {option('start-create-note', CirclePlus, startCopy.create, startCopy.createNote, onCreate)}
    {option('start-join-note', Link2, startCopy.join, startCopy.joinNote, onJoin)}
  </div>
}

/** Only the computer's name asks for a thought; the browser takes its suggested name unless someone opens it. */
function NamesStep({ initial, onNext, onBack }: { initial: Names | null; onNext(names: Names): void; onBack(): void }) {
  return <Panel icon={Laptop} title="给这个节点起名">
    <form className="grid gap-4" onSubmit={(event) => { event.preventDefault(); const form = event.currentTarget; onNext({ computer: value(form, 'computer').trim(), browser: value(form, 'browser').trim() || defaultBrowserName() }) }}>
      <Input label="这个节点叫什么？" name="computer" aria-label="这个节点叫什么？" required maxLength={128} autoComplete="off" defaultValue={initial?.computer || defaultComputerName()} />
      <Details label="这个浏览器的名字">
        <Input label="这个浏览器叫什么？" name="browser" aria-label="这个浏览器叫什么？" maxLength={128} autoComplete="off" defaultValue={initial?.browser ?? defaultBrowserName()} />
      </Details>
      <div className="flex justify-between gap-2">
        <Button type="button" variant="ghost" className="-ms-3" onClick={onBack}>上一步</Button>
        <Button type="submit">下一步</Button>
      </div>
    </form>
  </Panel>
}

type Run = ReturnType<typeof useGenerationAction>['run']

/** Step 2: the recovery password; the file is sealed with it right away. */
function PasswordStep({ busy, disabled, names, onBack, run }: { busy: boolean; disabled: boolean; names: Names; onBack(): void; run: Run }) {
  const device = useDevice()
  const [password, setPassword] = useState('')
  const [tried, setTried] = useState(false)
  const [mismatch, setMismatch] = useState(false)
  const weak = passwordStrength(password).level === 'weak'
  return <Panel icon={KeyRound} title="设置恢复密码">
    <p className="-mt-2 flex items-center gap-2 text-sm text-secondary"><LifeBuoy aria-hidden="true" className="size-4 shrink-0" />{recoveryCopy.passwordWhy}</p>
    <form className="grid gap-4" noValidate onSubmit={(event) => {
      event.preventDefault()
      const form = event.currentTarget
      const input = form.elements.namedItem('password') as HTMLInputElement, again = form.elements.namedItem('again') as HTMLInputElement
      if (passwordStrength(input.value).level === 'weak') { setTried(true); input.focus(); return }
      if (again.value !== input.value) { setMismatch(true); again.focus(); return }
      void run('create', async ({ rebind }) => {
        let work: Promise<void>
        try { work = device.createLocalNetwork(names.browser, passphrase(value(form, 'password')), names.computer, rebind) }
        finally { form.reset(); setPassword('') }
        await work
      })
    }}>
      <fieldset disabled={busy || disabled} className="grid gap-4">
        <div className="grid gap-1.5">
          <div ><PasswordInput label="恢复密码" name="password" autoComplete="new-password" aria-invalid={tried && weak || undefined} aria-describedby="password-hint" onChange={(event) => { setPassword(event.target.value); setTried(false); setMismatch(false) }} /></div>
          <PasswordStrength id="password-hint" password={password} tried={tried} />
        </div>
        <PasswordInput label={passwordCopy.again} name="again" autoComplete="new-password" error={mismatch ? passwordCopy.mismatch : undefined} onChange={() => setMismatch(false)} />
        <div className="flex justify-between gap-2">
          <Button type="button" variant="ghost" className="-ms-3" onClick={onBack}>上一步</Button>
          <Button type="submit" aria-busy={busy || undefined}>{busy ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : null}下一步</Button>
        </div>
      </fieldset>
    </form>
  </Panel>
}

/** Step 3: download the sealed file, confirm it is stored apart from the password, then create. */
function RecoveryStep({ busy, run }: { busy: boolean; run: Run }) {
  const device = useDevice()
  const [downloaded, setDownloaded] = useState(false)
  const [saved, setSaved] = useState(false)
  const [code, setCode] = useState('')
  const networkId = device.review?.networkId
  useEffect(() => {
    if (!networkId) return
    let live = true
    void recoveryCode(networkId).then((value) => { if (live) setCode(value) })
    return () => { live = false }
  }, [networkId])
  return <Panel icon={FileKey} title="保存恢复文件">
    <SaveRecoveryFile code={code} saved={saved} onSaved={setSaved} busy={busy} download={{ done: downloaded, run: () => void run('download', async ({ current }) => { await device.downloadBackup(); if (current()) setDownloaded(true) }) }} />
    <div className="grid gap-2">
      {/* Both lines share one cell and the line keeps the taller one's height, so checking the box never moves 完成创建 under the pointer. */}
      <p id="bootstrap-hint" className="grid text-sm text-secondary">
        <span className={cn('col-start-1 row-start-1', saved && 'invisible')}>{downloaded ? `勾选「${recoveryCopy.keptApart}」后，才能完成创建` : `下载恢复文件并勾选「${recoveryCopy.keptApart}」后，才能完成创建`}</span>
        <span className={cn('col-start-1 row-start-1', !saved && 'invisible')}>可以完成创建了</span>
      </p>
      <div className="flex justify-between gap-2">
        <Button type="button" variant="ghost" className="-ms-3" disabled={busy} onClick={device.cancelSensitive}>上一步</Button>
        <Button type="button" disabled={!saved || busy} aria-busy={busy || undefined} aria-describedby={saved ? undefined : 'bootstrap-hint'} onClick={() => void run('bootstrap', async () => {
          // Saved before creating so the workspace opens on step 4 instead of flashing first. Kept when creating fails: the network may exist anyway,
          // and the step is bound to this network_id, so it never shows on another one.
          if (networkId) startOnboarding(networkId)
          await device.confirmBootstrap(true)
        })}>{busy ? <LoaderCircle aria-hidden="true" className="animate-spin" /> : null}完成创建</Button>
      </div>
    </div>
  </Panel>
}

/** A browser joining through a link: it shows the safety code and waits for an admin to allow it. */
function BrowserJoin() {
  const device = useDevice()
  const joining = device.joining!
  const reconnecting = device.phase === 'reconnecting' || device.phase === 'disconnected'
  const checking = joining.status === 'checking', awaitingAcceptance = joining.status === 'pending'
  return <Panel icon={Hourglass} title={checking ? joinCopy.joining : awaitingAcceptance ? joinCopy.acceptOnManager : joinCopy.waiting}>
    {checking || awaitingAcceptance
      ? <p role="status" className="text-secondary">{checking ? joinCopy.checkingDelivery : joinCopy.acceptOnManagerHint}</p>
      : <JoinCode code={joining.code} admin={joining.admin} />}
    {reconnecting ? <>
      <p role="status" className="flex items-center gap-2 text-sm text-info"><LoaderCircle aria-hidden="true" className="size-4 shrink-0 animate-spin" />{joinCopy.reconnecting}</p>
      <p className="text-sm text-secondary">{joinCopy.offlineExit}</p>
    </> : null}
    <Button type="button" variant="ghost" className="-ms-3 w-fit" onClick={device.cancelJoin}>{joinCopy.stopWaiting}</Button>
    <Details><CopyDiagnostics lines={[['这个浏览器', device.identity?.deviceId], ['加入请求', joining.join_id]]} /></Details>
  </Panel>
}

/** The request reached one of the person's devices; both join pages say it the same way. */
function Reached() {
  return <p className="flex items-center gap-2 text-sm text-secondary"><ShieldCheck aria-hidden="true" className="size-4 shrink-0 text-success" />{joinCopy.reached}</p>
}
